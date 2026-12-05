mod input_normalizer;
mod protocol_adapter;
mod resources;
mod session;

#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use beankey_converter::{
    Candidate as ConverterCandidate, ComposingText, ConversionSession, DictionaryError,
    InputStyle as ConverterInputStyle, InputTableRegistry, LearningError, LmTypoCandidate,
    NormalConverter, PostCompositionPrediction, PostCompositionPredictor, PredictionMode,
    RequestOptions, SelectionError, ZenzConversionCache, ZenzConversionError,
    ZenzConversionOptions, ZenzEvaluator, ZenzLanguageModel, ZenzVersionConfig, convert,
    experimental_typo_correction, to_hiragana,
};

use crate::config::{DaemonConfig, LearningConfig};
use crate::protocol;
use crate::protocol::envelope::Body;
use crate::protocol::protocol_error::Code;
use crate::protocol::request::Payload;
use crate::zenz;

pub use self::resources::{ConversionResourceError, EngineOpenError};

use self::input_normalizer::{
    normalize_input_event, option_direct_input_text, surrounding_context,
    surrounding_with_left_context, valid_event_text,
};
use self::protocol_adapter::{make_state, protocol_error, state_envelope};
use self::resources::SharedResources;
use self::session::{
    DisplayCandidate, InputLanguage, InputMode, SessionRequestResult, SessionState,
    current_marked_text, input_prediction, insert_event, lifecycle_commit_text,
    reveal_additional_candidate, selection_number, suffix_edit_prediction,
};

/// Practical upper bound for sessions carried by one frontend connection.
const MAX_SESSIONS_PER_CONNECTION: usize = 64;

pub struct Engine {
    resources: Arc<SharedResources>,
    /// Active sessions carried by this connection. `EndSession` removes the
    /// entry instead of only resetting it, so the per-connection limit counts
    /// live sessions and an ended ID becomes unknown.
    sessions: HashMap<String, SessionState>,
    zenz_evaluator: ZenzEvaluator,
    /// Cancellation scope shared by the inference bursts of this connection.
    zenz_cancellation: zenz::ZenzCancellation,
}

/// Per-request view over the shared resources, one session, and the native
/// evaluation cache. The registry entry and the resources are borrowed through
/// separate fields so candidate handling never removes a session to appease the
/// borrow checker.
struct SessionContext<'a> {
    resources: &'a SharedResources,
    zenz_evaluator: &'a mut ZenzEvaluator,
    zenz_cancellation: &'a zenz::ZenzCancellation,
}

impl Engine {
    /// Creates a connection-owned session registry and evaluation cache, retaining
    /// the already-open shared resources. Native model operations alone serialize.
    pub(crate) fn for_connection(&self) -> Self {
        Self {
            resources: Arc::clone(&self.resources),
            sessions: HashMap::new(),
            zenz_evaluator: ZenzEvaluator::default(),
            zenz_cancellation: zenz::ZenzCancellation::default(),
        }
    }

    fn from_resources(resources: SharedResources) -> Self {
        Self {
            resources: Arc::new(resources),
            sessions: HashMap::new(),
            zenz_evaluator: ZenzEvaluator::default(),
            zenz_cancellation: zenz::ZenzCancellation::default(),
        }
    }

    pub fn open(dictionary_path: impl AsRef<Path>) -> Result<Self, DictionaryError> {
        Ok(Self::from_resources(SharedResources::open(
            dictionary_path,
        )?))
    }

    pub fn open_with_zenz_model(
        dictionary_path: impl AsRef<Path>,
        model: Box<dyn ZenzLanguageModel + Send>,
    ) -> Result<Self, DictionaryError> {
        Ok(Self::from_resources(SharedResources::open_with_zenz_model(
            dictionary_path,
            model,
        )?))
    }

    pub fn open_with_llama(
        dictionary_path: impl AsRef<Path>,
        model_path: impl AsRef<Path>,
    ) -> Result<Self, EngineOpenError> {
        Ok(Self::from_resources(SharedResources::open_with_llama(
            dictionary_path,
            model_path,
        )?))
    }

    /// Requests cooperative cancellation of this connection's in-flight Zenzai
    /// inference.
    ///
    /// A disconnect, deadline or session reset can call this from another thread;
    /// the model lock is never taken, so an active decode observes the abort flag.
    /// Bursts owned by other connections are left untouched.
    pub fn cancel_zenz_inference(&self) {
        if let Some(model) = &self.resources.zenz_model {
            model.cancel(&self.zenz_cancellation);
        }
    }

    /// Cancels inference for every connection when the daemon is shutting down.
    pub fn cancel_all_zenz_inference(&self) {
        if let Some(model) = &self.resources.zenz_model {
            model.cancel_all();
        }
    }

    /// Wires the connection liveness probe into this connection's cancellation.
    pub(crate) fn watch_connection(&self, probe: impl Fn() -> bool + Send + Sync + 'static) {
        self.zenz_cancellation.watch_connection(probe);
    }

    /// Flushes staged learning without requiring an `EndSession` request.
    pub fn commit_learning(&self) -> Result<bool, LearningError> {
        match &self.resources.learning_memory {
            Some(memory) => memory.commit(),
            None => Ok(false),
        }
    }

    pub fn open_with_config(
        config: &DaemonConfig,
        assets_directory: impl AsRef<Path>,
        learning_directory: impl AsRef<Path>,
    ) -> Result<Self, EngineOpenError> {
        let assets = assets_directory.as_ref();
        let mut resources =
            SharedResources::open_with_llama(assets.join("dictionary"), assets.join("model.gguf"))?;
        resources.load_hunspell(
            assets.join("hunspell-english/en_US"),
            assets.join("hunspell-greek/el_GR"),
        )?;
        resources.load_learning(learning_directory, &config.learning)?;
        resources.load_text_replacer(assets.join("emoji-dictionary.txt"))?;
        resources.load_conversion_resources(&config.conversion)?;
        resources.apply_conversion_options(&config.conversion)?;
        resources.apply_zenz_options(&config.zenz);
        resources.load_zenz_personalization(&config.zenz)?;
        resources.load_lm_typo(&config.lm_typo, assets)?;
        Ok(Self::from_resources(resources))
    }

    pub fn open_with_hunspell(
        dictionary_path: impl AsRef<Path>,
        english_dictionary: impl AsRef<Path>,
        greek_dictionary: impl AsRef<Path>,
    ) -> Result<Self, EngineOpenError> {
        let mut resources = SharedResources::open(dictionary_path)?;
        resources.load_hunspell(english_dictionary, greek_dictionary)?;
        resources.request_options.foreign_prediction = PredictionMode::Automatic;
        Ok(Self::from_resources(resources))
    }

    pub fn open_with_learning(
        dictionary_path: impl AsRef<Path>,
        learning_directory: impl AsRef<Path>,
    ) -> Result<Self, EngineOpenError> {
        let mut resources = SharedResources::open(dictionary_path)?;
        resources.load_learning(learning_directory, &LearningConfig::default())?;
        Ok(Self::from_resources(resources))
    }

    pub fn open_with_emoji(
        dictionary_path: impl AsRef<Path>,
        emoji_dictionary: impl AsRef<Path>,
    ) -> Result<Self, EngineOpenError> {
        let mut resources = SharedResources::open(dictionary_path)?;
        resources.load_text_replacer(emoji_dictionary)?;
        Ok(Self::from_resources(resources))
    }

    pub fn open_with_conversion_resources(
        dictionary_path: impl AsRef<Path>,
        conversion: &crate::config::ConversionConfig,
    ) -> Result<Self, EngineOpenError> {
        let mut resources = SharedResources::open(dictionary_path)?;
        resources.load_conversion_resources(conversion)?;
        resources.apply_conversion_options(conversion)?;
        Ok(Self::from_resources(resources))
    }

    /// Post-composition predictions for the most recently committed candidate,
    /// including emoji replacements from the configured text replacer.
    ///
    /// `None` means the session is unknown. The wire protocol does not expose
    /// post-composition predictions yet, so this is the daemon-side boundary
    /// that proto v2 will surface.
    pub fn post_composition_predictions(
        &self,
        session_id: &str,
    ) -> Option<Result<Vec<PostCompositionPrediction>, DictionaryError>> {
        let session = self.sessions.get(session_id)?;
        let dictionary = &self.resources.dictionary;
        let predictor = match self.resources.text_replacer.as_deref() {
            Some(text_replacer) => {
                PostCompositionPredictor::with_text_replacer(dictionary, text_replacer)
            }
            None => PostCompositionPredictor::new(dictionary),
        };
        Some(
            session
                .conversion
                .request_post_composition_predictions(&predictor),
        )
    }

    pub fn handle(&mut self, envelope: protocol::Envelope) -> protocol::Envelope {
        let request_id = envelope.request_id;
        let session_id = envelope.session_id.clone();
        let payload = match envelope.body {
            Some(Body::Request(request)) => match request.payload {
                Some(payload) => payload,
                None => {
                    return protocol_error(
                        request_id,
                        session_id,
                        Code::InvalidPayload,
                        "missing request payload",
                    );
                }
            },
            Some(Body::Response(_)) => {
                return protocol_error(
                    request_id,
                    session_id,
                    Code::InvalidPayload,
                    "response payload sent as a request",
                );
            }
            None => {
                return protocol_error(
                    request_id,
                    session_id,
                    Code::InvalidPayload,
                    "missing envelope body",
                );
            }
        };
        match payload {
            Payload::StartSession(start) => {
                if self
                    .sessions
                    .get(&session_id)
                    .is_some_and(|session| request_id <= session.last_request_id)
                {
                    return protocol_error(
                        request_id,
                        session_id,
                        Code::OutOfOrderRequest,
                        "request ID is not greater than the previous request",
                    );
                }
                if !self.sessions.contains_key(&session_id)
                    && self.sessions.len() >= MAX_SESSIONS_PER_CONNECTION
                {
                    return protocol_error(
                        request_id,
                        session_id,
                        Code::InvalidPayload,
                        format!(
                            "per-connection session limit of {MAX_SESSIONS_PER_CONNECTION} reached"
                        ),
                    );
                }
                let resources = &self.resources;
                let surrounding = match surrounding_context(start.surrounding_text.as_ref()) {
                    Ok(surrounding) => surrounding,
                    Err(message) => {
                        return protocol_error(
                            request_id,
                            session_id,
                            Code::InvalidPayload,
                            message,
                        );
                    }
                };
                let mut conversion = ConversionSession::new();
                conversion.import_dynamic_user_dictionary(
                    resources.user_dictionary.as_ref().clone(),
                    resources.desktop_shortcuts.clone(),
                );
                if let Some(path) = &resources.user_dictionary_directory
                    && let Err(error) = conversion.update_user_dictionary_path(path.clone())
                {
                    return protocol_error(
                        request_id,
                        session_id,
                        Code::Internal,
                        format!("user dictionary initialization failed: {error}"),
                    );
                }
                if let Some(provider) = &resources.foreign_completion_provider {
                    conversion.set_foreign_completion_provider(provider.clone());
                }
                if let Some(memory) = &resources.learning_memory
                    && let Err(error) = conversion.set_learning_memory(memory.clone())
                {
                    return protocol_error(
                        request_id,
                        session_id,
                        Code::Internal,
                        format!("learning memory initialization failed: {error}"),
                    );
                }
                self.sessions.insert(
                    session_id.clone(),
                    SessionState {
                        conversion,
                        input_style: resources.default_input_style.clone(),
                        last_request_id: request_id,
                        selected_candidate: 0,
                        input_mode: InputMode::None,
                        display_candidates: Vec::new(),
                        preview_candidate_index: None,
                        additional_candidate_count: 0,
                        segment_surface_count: None,
                        last_was_backspace: false,
                        prediction: None,
                        backspace_correction: None,
                        live_conversion_enabled: resources.live_conversion,
                        surrounding,
                        request_options: RequestOptions {
                            keyboard_language: resources.default_keyboard_language,
                            ..resources.request_options.clone()
                        },
                        live_candidate: None,
                        typo_corrections: Vec::new(),
                        typo_selection: 0,
                        typo_return_mode: InputMode::None,
                        lm_typo_available: resources.lm_typo_enabled,
                        learning_available: resources.learning_available,
                        learning_writable: resources.learning_writable,
                        zenz_cache: ZenzConversionCache::default(),
                        unicode_input: String::new(),
                        input_language: InputLanguage::Japanese,
                    },
                );
                state_envelope(
                    request_id,
                    session_id,
                    protocol::StateResponse {
                        reset: true,
                        input_state: protocol::InputState::None as i32,
                        candidate_window: protocol::CandidateWindow::Hidden as i32,
                        lm_typo_available: resources.lm_typo_enabled,
                        learning_available: resources.learning_available,
                        learning_writable: resources.learning_writable,
                        ..Default::default()
                    },
                )
            }
            request => self.handle_session_request(request_id, session_id, request),
        }
    }

    fn handle_session_request(
        &mut self,
        request_id: u64,
        session_id: String,
        request: Payload,
    ) -> protocol::Envelope {
        let Self {
            resources,
            sessions,
            zenz_evaluator,
            zenz_cancellation,
        } = self;
        let Some(session) = sessions.get_mut(&session_id) else {
            return protocol_error(
                request_id,
                session_id,
                Code::UnknownSession,
                "unknown session",
            );
        };
        if request_id <= session.last_request_id {
            return protocol_error(
                request_id,
                session_id,
                Code::OutOfOrderRequest,
                "request ID is not greater than the previous request",
            );
        }
        session.last_request_id = request_id;
        let mut context = SessionContext {
            resources: &*resources,
            zenz_evaluator,
            zenz_cancellation,
        };
        let mut retire = false;
        let response = match request {
            Payload::EndSession(end) => {
                // Ending always retires the registry entry, including when the
                // learning flush fails: the frontend is done with this ID.
                retire = true;
                Self::end_session(session, end.commit_composition, &resources.tables)
            }
            Payload::RequestTypoCorrections(_) => {
                match context.request_typo_corrections(session, session.conversion.composing()) {
                    Ok(candidates) if !candidates.is_empty() => {
                        session.begin_typo_correction(candidates);
                        Ok(make_state(session, true, String::new(), false))
                    }
                    Ok(_) => {
                        session.exit_typo_correction();
                        Ok(make_state(session, true, String::new(), false))
                    }
                    Err((code, message)) => Err((code, message)),
                }
            }
            Payload::ResetSession(_) => {
                session.reset();
                Ok(protocol::StateResponse {
                    reset: true,
                    input_state: protocol::InputState::None as i32,
                    candidate_window: protocol::CandidateWindow::Hidden as i32,
                    lm_typo_available: session.lm_typo_available,
                    learning_available: session.learning_available,
                    learning_writable: session.learning_writable,
                    ..Default::default()
                })
            }
            Payload::KeyEvent(event) => {
                let updated = event
                    .surrounding_text
                    .as_ref()
                    .map(|surrounding| surrounding_context(Some(surrounding)))
                    .transpose();
                match updated {
                    Ok(Some(surrounding)) => {
                        session.surrounding = surrounding;
                        context.handle_key(session, event)
                    }
                    Ok(None) => context.handle_key(session, event),
                    Err(message) => Err((Code::InvalidPayload, message)),
                }
            }
            Payload::SelectCandidate(selection) => {
                if session.input_mode == InputMode::TypoCorrection {
                    context.commit_typo_correction(session, selection.index as usize)
                } else {
                    context.select_candidate(session, selection.index as usize)
                }
            }
            Payload::ForgetCandidate(forget) => {
                session.exit_typo_correction();
                context.forget_candidate(session, forget.index as usize)
            }
            Payload::ResetLearning(_) => {
                session.exit_typo_correction();
                context.reset_learning(session)
            }
            Payload::CommitComposition(_) => {
                let commit = lifecycle_commit_text(session, &resources.tables);
                let consumed = !commit.is_empty();
                session.reset();
                Ok(make_state(session, consumed, commit, true))
            }
            Payload::StartSession(_) => {
                Err((Code::InvalidPayload, "invalid session request".into()))
            }
        };
        if response.is_err() && !retire {
            // Failures other than EndSession keep the session so the frontend
            // can retry; only EndSession releases the registry slot.
            session.reset();
        }
        if retire {
            // The ID is unknown from now on and the slot is reclaimed for a
            // later StartSession.
            sessions.remove(&session_id);
        }
        match response {
            Ok(response) => state_envelope(request_id, session_id, response),
            Err((code, message)) => protocol_error(request_id, session_id, code, message),
        }
    }

    /// Ends one session, preserving any committed text even when the learning
    /// flush fails.
    fn end_session(
        session: &mut SessionState,
        commit_composition: bool,
        tables: &InputTableRegistry,
    ) -> SessionRequestResult<protocol::StateResponse> {
        let commit = if commit_composition {
            lifecycle_commit_text(session, tables)
        } else {
            String::new()
        };
        let learning = session.conversion.commit_learning();
        let consumed = !commit.is_empty();
        session.reset();
        if let Err(error) = learning {
            if commit.is_empty() {
                return Err((
                    Code::Internal,
                    format!("learning memory commit failed: {error}"),
                ));
            }
            // The application must still receive the text the user committed;
            // dropping it here would silently lose input.
            eprintln!("beankey-daemon: learning memory commit failed on session end: {error}");
        }
        Ok(make_state(session, consumed, commit, true))
    }
}

impl SessionContext<'_> {
    fn request_typo_corrections(
        &self,
        session: &SessionState,
        composing: &ComposingText,
    ) -> SessionRequestResult<Vec<LmTypoCandidate>> {
        if !self.resources.lm_typo_enabled {
            return Err((
                Code::InvalidPayload,
                "LM typo correction is disabled".into(),
            ));
        }
        let mut model = self.resources.lm_typo_ngram.clone();
        let model = model.as_mut().ok_or_else(|| {
            (
                Code::Internal,
                "N-gram model is unavailable for LM typo correction".into(),
            )
        })?;
        match experimental_typo_correction(
            model,
            session.surrounding.left.as_deref().unwrap_or(""),
            composing,
            composing
                .input()
                .last()
                .map_or(&session.input_style, |element| &element.input_style),
            &self.resources.tables,
            &self.resources.lm_typo_config,
        ) {
            Ok(candidates) => Ok(candidates),
            Err(error) if error.is_context_capacity_exceeded() => Ok(Vec::new()),
            Err(error) => Err((
                Code::Internal,
                format!("LM typo correction failed: {error}"),
            )),
        }
    }

    fn update_backspace_correction(
        &mut self,
        session: &mut SessionState,
        previous: &ComposingText,
    ) -> SessionRequestResult<()> {
        let Some(reading) = self
            .request_typo_corrections(session, previous)?
            .into_iter()
            .map(|candidate| to_hiragana(&candidate.converted_text))
            .find(|reading| !reading.is_empty())
        else {
            return Ok(());
        };
        let display = self.converted_reading(session, &reading)?;
        let previous_display = self.converted_reading(session, &previous.surface())?;
        if display != previous_display {
            session.backspace_correction = Some((display, reading));
        }
        Ok(())
    }

    fn converted_reading(
        &mut self,
        session: &SessionState,
        reading: &str,
    ) -> SessionRequestResult<String> {
        // ponytail: clone session state to reuse conversion; extract a narrower
        // conversion request if profiling shows this copy matters on Backspace.
        let mut preview = session.clone();
        preview.reset();
        preview.surrounding.right = None;
        preview.request_options.japanese_prediction = PredictionMode::Disabled;
        preview.request_options.foreign_prediction = PredictionMode::Disabled;
        preview
            .conversion
            .insert_str(reading, ConverterInputStyle::Direct, &self.resources.tables);
        self.request_candidates(&mut preview)?;
        Ok(preview
            .conversion
            .candidates()
            .first()
            .map_or_else(|| reading.to_owned(), |candidate| candidate.text.clone()))
    }

    fn handle_key(
        &mut self,
        session: &mut SessionState,
        event: protocol::KeyEvent,
    ) -> SessionRequestResult<protocol::StateResponse> {
        let action = protocol::UserAction::try_from(event.action)
            .unwrap_or(protocol::UserAction::Unspecified);

        if session.input_mode == InputMode::TypoCorrection {
            match action {
                protocol::UserAction::Down => {
                    session.move_typo_selection(1);
                    return Ok(make_state(session, true, String::new(), false));
                }
                protocol::UserAction::Up => {
                    session.move_typo_selection(-1);
                    return Ok(make_state(session, true, String::new(), false));
                }
                protocol::UserAction::Space if !event.shift => {
                    session.move_typo_selection(1);
                    return Ok(make_state(session, true, String::new(), false));
                }
                protocol::UserAction::Space => {
                    session.move_typo_selection(-1);
                    return Ok(make_state(session, true, String::new(), false));
                }
                protocol::UserAction::Enter => {
                    return self.commit_typo_correction(session, session.typo_selection);
                }
                protocol::UserAction::Escape => {
                    session.exit_typo_correction();
                    return Ok(make_state(session, true, String::new(), false));
                }
                _ => session.exit_typo_correction(),
            }
        }

        if action == protocol::UserAction::Input
            && session.input_mode == InputMode::None
            && session.input_language == InputLanguage::Japanese
            && self.resources.input_behavior.option_direct_full_width_input
            && event.option
            && let Some(text) =
                option_direct_input_text(&event, self.resources.input_behavior.type_backslash)
        {
            return Ok(make_state(session, true, text, false));
        }

        let normalized = normalize_input_event(&event, self.resources.input_behavior);

        if session.input_mode == InputMode::Unicode {
            return self.handle_unicode_input(session, action, &event);
        }

        if action == protocol::UserAction::StartUnicodeInput {
            return self.enter_unicode_input(session);
        }

        if action == protocol::UserAction::Eisu {
            if session.input_mode == InputMode::Selecting {
                let mut response = self.select_candidate(session, session.selected_candidate)?;
                session.input_language = InputLanguage::English;
                response.input_language = protocol::InputLanguage::English as i32;
                return Ok(response);
            }
            session.input_language = InputLanguage::English;
            return Ok(make_state(session, true, String::new(), false));
        }

        if action == protocol::UserAction::Kana {
            session.input_language = InputLanguage::Japanese;
            return Ok(make_state(session, true, String::new(), false));
        }

        if action == protocol::UserAction::Space
            && session.input_mode == InputMode::Composing
            && session.input_language == InputLanguage::English
        {
            session
                .conversion
                .insert_str(" ", ConverterInputStyle::Direct, &self.resources.tables);
            session.segment_surface_count = None;
            session.last_was_backspace = false;
            session.backspace_correction = None;
            session.clear_presentation();
            return Ok(make_state(session, true, String::new(), false));
        }

        if action == protocol::UserAction::Input
            && session.input_mode == InputMode::None
            && session.input_language == InputLanguage::English
        {
            let input = if event.input.is_empty() {
                normalized.text.clone()
            } else {
                event.input.clone()
            };
            if !input.is_empty() && !input.chars().any(char::is_control) {
                return Ok(make_state(session, true, input, false));
            }
        }

        if action == protocol::UserAction::Input
            && session.input_mode == InputMode::Selecting
            && let Some(number) = selection_number(&normalized.text)
        {
            if number == 0 {
                let commit = current_marked_text(session, &self.resources.tables);
                session.reset();
                insert_event(
                    session,
                    &event,
                    &normalized.text,
                    &normalized.logical,
                    &self.resources.tables,
                );
                session.input_mode = InputMode::Composing;
                self.request_candidates(session)?;
                return Ok(make_state(session, true, commit, false));
            }
            let page_start = session.selected_candidate / 9 * 9;
            let index = page_start + number - 1;
            return self.select_candidate(session, index);
        }

        match action {
            protocol::UserAction::Backspace if !session.conversion.composing().is_empty() => {
                let composing = session.conversion.composing();
                let to_end = composing.surface_graphemes().len() - composing.cursor();
                session.conversion.move_cursor(to_end as isize);
                let previous = (self.resources.lm_typo_enabled
                    && session.backspace_correction.is_none())
                .then(|| session.conversion.composing().clone());
                session
                    .conversion
                    .delete_backward(1, &self.resources.tables);
                session.segment_surface_count = None;
                session.last_was_backspace = true;
                if session.conversion.composing().is_empty() {
                    session.reset();
                    return Ok(make_state(session, true, String::new(), true));
                }
                session.input_mode = InputMode::Composing;
                session.clear_presentation();
                self.request_candidates(session)?;
                // azooKey-Desktop deliberately shows the raw reading immediately after deletion.
                session.live_candidate = None;
                if let Some(previous) = previous {
                    self.update_backspace_correction(session, &previous)?;
                }
                if let Some((display, target)) = &session.backspace_correction {
                    let correction = suffix_edit_prediction(
                        &session.conversion.composing().surface(),
                        target,
                        display,
                    );
                    if let Some(correction) = correction {
                        session.prediction = Some(correction);
                    } else {
                        session.backspace_correction = None;
                    }
                }
                return Ok(make_state(session, true, String::new(), false));
            }
            protocol::UserAction::Escape => match session.input_mode {
                InputMode::None => return Ok(make_state(session, false, String::new(), false)),
                InputMode::Composing => {
                    session.reset();
                    return Ok(make_state(session, true, String::new(), true));
                }
                InputMode::Previewing => {
                    session.input_mode = InputMode::Composing;
                    return Ok(make_state(session, true, String::new(), false));
                }
                InputMode::Selecting => {
                    session.input_mode = if self.resources.live_conversion {
                        InputMode::Composing
                    } else {
                        InputMode::Previewing
                    };
                    return Ok(make_state(session, true, String::new(), false));
                }
                InputMode::Unicode => {
                    unreachable!("Unicode input is handled before the main state machine")
                }
                InputMode::TypoCorrection => {
                    unreachable!("typo correction is handled before the main state machine")
                }
            },
            protocol::UserAction::Enter if session.input_mode != InputMode::None => {
                if session.input_mode == InputMode::Selecting {
                    return self.select_candidate(session, session.selected_candidate);
                }
                let commit = current_marked_text(session, &self.resources.tables);
                self.learn_current_marked_candidate(session, &commit)?;
                session.reset();
                return Ok(make_state(session, true, commit, true));
            }
            protocol::UserAction::Space => match session.input_mode {
                InputMode::None => {
                    let full_width = session.input_language == InputLanguage::Japanese
                        && event.shift == self.resources.input_behavior.type_half_space;
                    let commit = if full_width { "　" } else { " " }.to_owned();
                    return Ok(make_state(session, true, commit, false));
                }
                InputMode::Composing => {
                    session.conversion.insert_composition_separator(
                        session.input_style.clone(),
                        &self.resources.tables,
                    );
                    session.last_was_backspace = false;
                    if self.resources.live_conversion {
                        session.input_mode = InputMode::Selecting;
                        self.request_rich_candidates(session)?;
                        session.selected_candidate = 0;
                    } else {
                        session.input_mode = InputMode::Previewing;
                        self.request_candidates(session)?;
                        session.selected_candidate =
                            session.preview_candidate_index.unwrap_or_default();
                    }
                    return Ok(make_state(session, true, String::new(), false));
                }
                InputMode::Previewing => {
                    self.request_rich_candidates(session)?;
                    session.input_mode = InputMode::Selecting;
                    session.selected_candidate = 0;
                    return Ok(make_state(session, true, String::new(), false));
                }
                InputMode::Selecting => {
                    let count = session.display_candidates.len();
                    if count > 0 {
                        session.selected_candidate = if event.shift {
                            session.selected_candidate.saturating_sub(1)
                        } else {
                            (session.selected_candidate + 1).min(count - 1)
                        };
                    }
                    return Ok(make_state(session, true, String::new(), false));
                }
                InputMode::Unicode => {
                    unreachable!("Unicode input is handled before the main state machine")
                }
                InputMode::TypoCorrection => {
                    unreachable!("typo correction is handled before the main state machine")
                }
            },
            protocol::UserAction::Down => match session.input_mode {
                InputMode::Composing | InputMode::Previewing => {
                    session.conversion.insert_composition_separator(
                        session.input_style.clone(),
                        &self.resources.tables,
                    );
                    session.last_was_backspace = false;
                    self.request_rich_candidates(session)?;
                    session.input_mode = InputMode::Selecting;
                    session.selected_candidate = 0;
                    return Ok(make_state(session, true, String::new(), false));
                }
                InputMode::Selecting => {
                    let count = session.display_candidates.len();
                    if count > 0 {
                        session.selected_candidate =
                            (session.selected_candidate + 1).min(count - 1);
                    }
                    return Ok(make_state(session, true, String::new(), false));
                }
                InputMode::None => return Ok(make_state(session, false, String::new(), false)),
                InputMode::Unicode => {
                    unreachable!("Unicode input is handled before the main state machine")
                }
                InputMode::TypoCorrection => {
                    unreachable!("typo correction is handled before the main state machine")
                }
            },
            protocol::UserAction::Up => {
                if session.input_mode == InputMode::Selecting {
                    if session.selected_candidate == 0 && session.additional_candidate_count < 5 {
                        reveal_additional_candidate(session, &self.resources.tables);
                    } else {
                        session.selected_candidate = session.selected_candidate.saturating_sub(1);
                    }
                }
                let consumed = session.input_mode != InputMode::None;
                return Ok(make_state(session, consumed, String::new(), false));
            }
            protocol::UserAction::Left | protocol::UserAction::Right
                if event.shift && session.input_mode != InputMode::None =>
            {
                if let Some(remaining) = session
                    .display_candidates
                    .get(session.selected_candidate)
                    .map(|candidate| candidate.remainder.as_str())
                    .filter(|_| session.input_mode == InputMode::Selecting)
                {
                    let prefix = session
                        .display_candidates
                        .get(session.selected_candidate)
                        .map(|candidate| {
                            session.conversion.consumed_surface_count(
                                &candidate.candidate,
                                &self.resources.tables,
                            )
                        })
                        .unwrap_or_else(|| {
                            session
                                .conversion
                                .composing()
                                .surface_graphemes()
                                .len()
                                .saturating_sub(remaining.chars().count())
                        });
                    let cursor = session.conversion.composing().cursor();
                    session
                        .conversion
                        .move_cursor(prefix as isize - cursor as isize);
                }
                let total = session.conversion.composing().surface_graphemes().len();
                let current = session.conversion.composing().cursor();
                let target = if action == protocol::UserAction::Right {
                    if current >= total { 1 } else { current + 1 }
                } else {
                    current.saturating_sub(1).max(1)
                };
                session
                    .conversion
                    .move_cursor(target as isize - current as isize);
                session.segment_surface_count = Some(target);
                session.last_was_backspace = false;
                session.input_mode = InputMode::Selecting;
                session.clear_presentation();
                self.request_candidates(session)?;
                session.live_candidate = None;
                return Ok(make_state(session, true, String::new(), false));
            }
            protocol::UserAction::Right if session.input_mode == InputMode::Selecting => {
                return self.select_candidate_with_remainder_mode(
                    session,
                    session.selected_candidate,
                    InputMode::Selecting,
                );
            }
            protocol::UserAction::Left | protocol::UserAction::Right
                if session.input_mode != InputMode::None =>
            {
                return Ok(make_state(session, true, String::new(), false));
            }
            protocol::UserAction::Tab if session.input_mode != InputMode::None => {
                if session.input_mode == InputMode::Composing
                    && let Some(prediction) = session.prediction.clone()
                {
                    session.last_was_backspace = false;
                    if let Some(candidate) = prediction.candidate {
                        if !session
                            .conversion
                            .accept_prediction_candidate(&candidate, &self.resources.tables)
                        {
                            return Ok(make_state(session, true, String::new(), false));
                        }
                    } else {
                        if prediction.delete_count > 0 {
                            session
                                .conversion
                                .delete_backward(prediction.delete_count, &self.resources.tables);
                        }
                        session.backspace_correction = None;
                        if prediction.append_text.is_empty() {
                            session.last_was_backspace = true;
                        } else {
                            session.conversion.insert_str(
                                &prediction.append_text,
                                ConverterInputStyle::Direct,
                                &self.resources.tables,
                            );
                        }
                    }
                    self.request_candidates(session)?;
                }
                return Ok(make_state(session, true, String::new(), false));
            }
            protocol::UserAction::Hiragana
            | protocol::UserAction::Katakana
            | protocol::UserAction::HalfWidthKatakana
            | protocol::UserAction::FullWidthRoman
            | protocol::UserAction::HalfWidthRoman
                if session.input_mode != InputMode::None =>
            {
                let representation_index = match action {
                    protocol::UserAction::HalfWidthRoman => 0,
                    protocol::UserAction::FullWidthRoman => 1,
                    protocol::UserAction::HalfWidthKatakana => 2,
                    protocol::UserAction::Katakana => 3,
                    protocol::UserAction::Hiragana => 4,
                    _ => unreachable!(),
                };
                let selected = (session.input_mode == InputMode::Selecting)
                    .then(|| {
                        session
                            .display_candidates
                            .get(session.selected_candidate)
                            .map(|candidate| candidate.candidate.clone())
                    })
                    .flatten();
                let transformed = session
                    .conversion
                    .desktop_additional_candidates(selected.as_ref(), &self.resources.tables)
                    .into_iter()
                    .nth(representation_index)
                    .expect("desktop representations have a fixed shape")
                    .0;
                return self.commit_candidate(session, transformed, InputMode::Selecting);
            }
            protocol::UserAction::Forget if session.input_mode == InputMode::Selecting => {
                return self.forget_candidate(session, session.selected_candidate);
            }
            protocol::UserAction::Consume => {
                let consumed = session.input_mode != InputMode::None;
                return Ok(make_state(session, consumed, String::new(), false));
            }
            protocol::UserAction::Input if valid_event_text(&event, &normalized.text) => {
                let commit = matches!(
                    session.input_mode,
                    InputMode::Previewing | InputMode::Selecting
                )
                .then(|| current_marked_text(session, &self.resources.tables))
                .unwrap_or_default();
                if !commit.is_empty() {
                    session.reset();
                } else {
                    session.clear_presentation();
                }
                session.segment_surface_count = None;
                session.last_was_backspace = false;
                insert_event(
                    session,
                    &event,
                    &normalized.text,
                    &normalized.logical,
                    &self.resources.tables,
                );
                session.input_mode = InputMode::Composing;
                self.request_candidates(session)?;
                return Ok(make_state(session, true, commit, false));
            }
            _ => {}
        }
        Ok(make_state(session, false, String::new(), false))
    }

    fn enter_unicode_input(
        &mut self,
        session: &mut SessionState,
    ) -> SessionRequestResult<protocol::StateResponse> {
        let mut commit = String::new();
        match session.input_mode {
            InputMode::None => {}
            InputMode::Composing | InputMode::Previewing => {
                commit = current_marked_text(session, &self.resources.tables);
                self.learn_current_marked_candidate(session, &commit)?;
                session.reset();
            }
            InputMode::Selecting => {
                let candidate = session
                    .display_candidates
                    .get(session.selected_candidate)
                    .map(|candidate| candidate.candidate.clone())
                    .ok_or_else(|| {
                        (
                            Code::InvalidPayload,
                            "selected candidate is outside the current candidates".to_owned(),
                        )
                    })?;
                commit = self.select_and_stage_learning(session, candidate)?;
                if !session.conversion.composing().is_empty() {
                    commit.push_str(&session.conversion.composing().surface());
                }
                session.reset();
            }
            InputMode::Unicode => {}
            InputMode::TypoCorrection => {
                unreachable!("typo correction is handled before Unicode input")
            }
        }
        session.input_mode = InputMode::Unicode;
        session.unicode_input.clear();
        Ok(make_state(session, true, commit, false))
    }

    fn handle_unicode_input(
        &mut self,
        session: &mut SessionState,
        action: protocol::UserAction,
        event: &protocol::KeyEvent,
    ) -> SessionRequestResult<protocol::StateResponse> {
        match action {
            protocol::UserAction::Input => {
                session.unicode_input.extend(
                    event
                        .input
                        .to_ascii_lowercase()
                        .chars()
                        .filter(char::is_ascii_hexdigit),
                );
                Ok(make_state(session, true, String::new(), false))
            }
            protocol::UserAction::Backspace => {
                if session.unicode_input.pop().is_none() {
                    session.reset();
                    return Ok(make_state(session, true, String::new(), true));
                }
                Ok(make_state(session, true, String::new(), false))
            }
            protocol::UserAction::Enter | protocol::UserAction::Space => {
                let commit = u32::from_str_radix(&session.unicode_input, 16)
                    .ok()
                    .and_then(char::from_u32)
                    .map(|value| value.to_string())
                    .unwrap_or_default();
                session.reset();
                Ok(make_state(session, true, commit, true))
            }
            protocol::UserAction::Escape => {
                session.reset();
                Ok(make_state(session, true, String::new(), true))
            }
            _ => Ok(make_state(session, true, String::new(), false)),
        }
    }

    fn select_candidate(
        &mut self,
        session: &mut SessionState,
        index: usize,
    ) -> SessionRequestResult<protocol::StateResponse> {
        self.select_candidate_with_remainder_mode(session, index, InputMode::Previewing)
    }

    fn select_candidate_with_remainder_mode(
        &mut self,
        session: &mut SessionState,
        index: usize,
        remainder_mode: InputMode,
    ) -> SessionRequestResult<protocol::StateResponse> {
        let selected = session
            .display_candidates
            .get(index)
            .map(|candidate| candidate.candidate.clone())
            .ok_or_else(|| {
                (
                    Code::InvalidPayload,
                    format!("candidate index {index} is outside the current candidates"),
                )
            })?;
        self.commit_candidate(session, selected, remainder_mode)
    }

    fn commit_candidate(
        &mut self,
        session: &mut SessionState,
        selected: ConverterCandidate,
        remainder_mode: InputMode,
    ) -> SessionRequestResult<protocol::StateResponse> {
        let commit = self.select_and_stage_learning(session, selected)?;
        let mut left_context = session.surrounding.left.clone().unwrap_or_default();
        left_context.push_str(&commit);
        session.clear_presentation();
        session.last_was_backspace = false;
        session.backspace_correction = None;
        if !session.conversion.composing().is_empty() {
            session.segment_surface_count = None;
            session.input_mode = remainder_mode;
            if let Err((code, message)) =
                self.request_candidates_with_context(session, true, Some(&left_context))
            {
                // The selection is already committed and learned. Losing it
                // because the remainder could not be converted would discard
                // text the application must receive, so drop the remainder
                // state and report the commit with a clean session instead.
                eprintln!(
                    "beankey-daemon: remainder conversion after commit failed ({code:?}): {message}"
                );
                session.reset();
                return Ok(make_state(session, true, commit, true));
            }
        } else {
            session.input_mode = InputMode::None;
        }
        let reset = session.conversion.composing().is_empty();
        Ok(make_state(session, true, commit, reset))
    }

    fn select_and_stage_learning(
        &mut self,
        session: &mut SessionState,
        candidate: ConverterCandidate,
    ) -> SessionRequestResult<String> {
        session
            .conversion
            .select_candidate_value(candidate, &self.resources.tables)
            .map_err(|error| match error {
                SelectionError::CandidateOutOfRange { .. } => (
                    Code::InvalidPayload,
                    format!("candidate selection failed: {error}"),
                ),
                SelectionError::Learning(_) => (
                    Code::Internal,
                    format!("candidate selection failed: {error}"),
                ),
            })
    }

    fn learn_current_marked_candidate(
        &mut self,
        session: &mut SessionState,
        marked_text: &str,
    ) -> SessionRequestResult<()> {
        let candidate = session
            .live_candidate
            .as_ref()
            .filter(|candidate| candidate.text == marked_text)
            .or_else(|| {
                session.display_candidates.iter().find_map(|candidate| {
                    (candidate.remainder.is_empty() && candidate.candidate.text == marked_text)
                        .then_some(&candidate.candidate)
                })
            })
            .cloned();
        let Some(candidate) = candidate else {
            return Ok(());
        };
        self.select_and_stage_learning(session, candidate)?;
        Ok(())
    }

    fn commit_typo_correction(
        &mut self,
        session: &mut SessionState,
        index: usize,
    ) -> SessionRequestResult<protocol::StateResponse> {
        let commit = session
            .typo_corrections
            .get(index)
            .map(|correction| correction.converted_text.clone())
            .ok_or_else(|| {
                (
                    Code::InvalidPayload,
                    format!("typo correction index {index} is outside the current candidates"),
                )
            })?;
        session.reset();
        Ok(make_state(session, true, commit, true))
    }

    fn forget_candidate(
        &mut self,
        session: &mut SessionState,
        index: usize,
    ) -> SessionRequestResult<protocol::StateResponse> {
        let candidate = session
            .display_candidates
            .get(index)
            .map(|candidate| candidate.candidate.clone())
            .ok_or_else(|| {
                (
                    Code::InvalidPayload,
                    format!("candidate index {index} is outside the current candidates"),
                )
            })?;
        session
            .conversion
            .forget_learning(&candidate)
            .map_err(|error| {
                (
                    Code::Internal,
                    format!("learning memory forget failed: {error}"),
                )
            })?;
        session.selected_candidate = 0;
        session.live_candidate = None;
        self.request_candidates(session)?;
        Ok(make_state(session, true, String::new(), false))
    }

    fn reset_learning(
        &mut self,
        session: &mut SessionState,
    ) -> SessionRequestResult<protocol::StateResponse> {
        session.conversion.reset_learning().map_err(|error| {
            (
                Code::Internal,
                format!("learning memory reset failed: {error}"),
            )
        })?;
        session.selected_candidate = 0;
        session.live_candidate = None;
        if !session.conversion.composing().is_empty() {
            self.request_candidates(session)?;
        }
        Ok(make_state(session, true, String::new(), false))
    }

    fn request_candidates(&mut self, session: &mut SessionState) -> SessionRequestResult<()> {
        self.request_candidates_with_context(session, false, None)
    }

    fn request_rich_candidates(&mut self, session: &mut SessionState) -> SessionRequestResult<()> {
        self.request_candidates_with_context(session, true, None)
    }

    fn request_candidates_with_context(
        &mut self,
        session: &mut SessionState,
        request_rich_candidates: bool,
        left_context: Option<&str>,
    ) -> SessionRequestResult<()> {
        if !session.last_was_backspace {
            session.backspace_correction = None;
        }
        let segment_request = session.segment_surface_count.is_some();
        if segment_request {
            session
                .conversion
                .begin_segment_request(&self.resources.tables);
        }
        let result = self.request_candidates_for_active_target(
            session,
            request_rich_candidates,
            left_context,
        );
        if segment_request {
            session.conversion.end_segment_request();
            if result.is_ok() {
                for candidate in &mut session.display_candidates {
                    candidate.remainder = session
                        .conversion
                        .remaining_after_candidate(&candidate.candidate, &self.resources.tables);
                }
            }
        }
        result
    }

    fn request_candidates_for_active_target(
        &mut self,
        session: &mut SessionState,
        request_rich_candidates: bool,
        left_context: Option<&str>,
    ) -> SessionRequestResult<()> {
        session.conversion.refresh_learning().map_err(|error| {
            (
                Code::Internal,
                format!("learning memory refresh failed: {error}"),
            )
        })?;
        let converter = NormalConverter::new(&self.resources.dictionary);
        let zenz_result = self.resources.zenz_model.as_ref().map(
            |shared_model| -> Result<_, ZenzConversionError> {
                let surrounding = surrounding_with_left_context(&session.surrounding, left_context);
                let version = version_with_context(&self.resources.zenz_version, &surrounding);
                let personalization = self
                    .resources
                    .zenz_personalization
                    .as_deref()
                    .map(zenz::ZenzPersonalizationModels::request);
                // `lock_scoped` resets stale cancellation after it owns the
                // model exclusively; resetting here would let a queued request
                // clear a cancellation meant for the active decode.
                // One lock covers the whole neural conversion and prediction burst;
                // IPC and session finalization stay outside it.
                let mut model = shared_model.lock_scoped(self.zenz_cancellation)?;
                let evaluated_candidate = convert(
                    &mut session.conversion,
                    &converter,
                    &self.resources.tables,
                    &mut model,
                    &mut *self.zenz_evaluator,
                    &mut session.zenz_cache,
                    ZenzConversionOptions {
                        version: &version,
                        request_rich_candidates: self.resources.zenz_rich_candidates
                            || request_rich_candidates,
                        inference_limit: self.resources.zenz_inference_limit,
                        personalization,
                    },
                )?;
                let prediction_override = if self.resources.zenz_predictive_input
                    && session.request_options.japanese_prediction != PredictionMode::Disabled
                {
                    Some(session.conversion.request_zenz_prediction(
                        &converter,
                        &self.resources.tables,
                        &mut model,
                        &mut *self.zenz_evaluator,
                        surrounding.left.as_deref().unwrap_or(""),
                        ZenzConversionOptions {
                            version: &version,
                            request_rich_candidates: false,
                            inference_limit: self.resources.zenz_inference_limit,
                            personalization,
                        },
                    )?)
                } else {
                    None
                };
                drop(model);
                let result = session
                    .conversion
                    .finalize_zenz_request_with_prediction_override(
                        &converter,
                        &self.resources.tables,
                        session.request_options.clone(),
                        prediction_override,
                    )?;
                Ok((result, evaluated_candidate))
            },
        );
        let zenz_result = match zenz_result {
            Some(Ok(result)) => Some(result),
            Some(Err(ZenzConversionError::Inference(error)))
                if error.is_context_capacity_exceeded() || error.is_cancelled() =>
            {
                // A model capacity limit or a cancelled/deadline-expired inference is
                // not a broken session. Discard partial neural drafts/constraints and
                // regenerate from the full composition without retrying inference.
                // The next request still tries inference (including personalization).
                session.zenz_cache = ZenzConversionCache::default();
                session.conversion.discard_zenz_inference_state();
                None
            }
            Some(Err(error)) => {
                return Err((
                    Code::Internal,
                    format!("Zenz candidate generation failed: {error}"),
                ));
            }
            None => None,
        };
        let (result, evaluated_candidate) = if let Some(result) = zenz_result {
            result
        } else {
            let result = session
                .conversion
                .request(
                    &converter,
                    &self.resources.tables,
                    session.request_options.clone(),
                )
                .map_err(|error| {
                    (
                        Code::Internal,
                        format!("candidate generation failed: {error}"),
                    )
                })?;
            (result, None)
        };
        let live_candidate = if self.resources.live_conversion
            && session.input_mode == InputMode::Composing
            && session.input_language == InputLanguage::Japanese
            && session.segment_surface_count.is_none()
            && session.conversion.composing().is_at_end()
            && !session.last_was_backspace
            && session.conversion.composing().surface_graphemes().len() > 1
        {
            result.main_results.first().cloned()
        } else {
            None
        };
        let candidates = if session.segment_surface_count.is_some() {
            result.main_results.clone()
        } else {
            session
                .conversion
                .desktop_candidates(&result, &self.resources.tables)
        };
        session.display_candidates = candidates
            .into_iter()
            .map(|candidate| {
                let remainder = session
                    .conversion
                    .remaining_after_candidate(&candidate, &self.resources.tables);
                let annotation = if evaluated_candidate.as_ref().is_some_and(|evaluated| {
                    candidate.composing_count == evaluated.composing_count
                        && candidate.entries == evaluated.entries
                }) {
                    "Zenzai".to_owned()
                } else {
                    String::new()
                };
                DisplayCandidate {
                    candidate,
                    remainder,
                    annotation,
                }
            })
            .collect();
        session.preview_candidate_index = result
            .main_results
            .first()
            .filter(|preview| {
                session
                    .conversion
                    .remaining_after_candidate(preview, &self.resources.tables)
                    .is_empty()
            })
            .and_then(|preview| {
                session.display_candidates.iter().position(|candidate| {
                    candidate.candidate.text == preview.text
                        && candidate.candidate.composing_count == preview.composing_count
                })
            });
        session.additional_candidate_count = 0;
        session.prediction = input_prediction(session, &result);
        if let Some(live_candidate) = &live_candidate
            && let Some(index) = session.display_candidates.iter().position(|candidate| {
                candidate.candidate.text == live_candidate.text
                    && candidate.candidate.composing_count == live_candidate.composing_count
            })
        {
            session.selected_candidate = index;
        }
        session.live_candidate = live_candidate;
        Ok(())
    }
}

fn version_with_context(
    version: &ZenzVersionConfig,
    surrounding: &session::SurroundingContext,
) -> ZenzVersionConfig {
    match version.clone() {
        ZenzVersionConfig::V2(mut config) => {
            config.left_context.clone_from(&surrounding.left);
            ZenzVersionConfig::V2(config)
        }
        ZenzVersionConfig::V3(mut config) => {
            config.left_context.clone_from(&surrounding.left);
            config.right_context.clone_from(&surrounding.right);
            ZenzVersionConfig::V3(config)
        }
    }
}
