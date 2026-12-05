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
    InputStyle as ConverterInputStyle, LearningError, LmTypoCandidate, NormalConverter,
    PostCompositionPrediction, PostCompositionPredictor, PredictionMode, RequestOptions,
    SelectionError, ZenzConversionCache, ZenzConversionError, ZenzConversionOptions, ZenzEvaluator,
    ZenzLanguageModel, ZenzVersionConfig, convert, experimental_typo_correction_with_reference,
    to_hiragana,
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
use self::protocol_adapter::{make_state, protocol_error, reset_state, state_envelope};
use self::resources::SharedResources;
use self::session::{
    DisplayCandidate, InputLanguage, InputMode, ModeKind, SessionRequestError,
    SessionRequestResult, SessionState, current_marked_text, input_prediction, insert_event,
    reveal_additional_candidate, selection_number, suffix_edit_prediction,
};

/// Practical upper bound for sessions carried by one frontend connection.
const MAX_SESSIONS_PER_CONNECTION: usize = 64;

/// Process-wide daemon state.
///
/// The runtime owns the immutable conversion resources plus the lifecycle that
/// outlives a connection: process-level inference cancellation and the final
/// learning flush. Each frontend connection receives an independent
/// [`Engine`] that borrows those resources and owns only its sessions.
pub struct DaemonRuntime {
    resources: Arc<SharedResources>,
}

impl DaemonRuntime {
    fn from_resources(resources: SharedResources) -> Self {
        Self {
            resources: Arc::new(resources),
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

    pub fn open_with_config(
        config: &DaemonConfig,
        assets_directory: impl AsRef<Path>,
        learning_directory: impl AsRef<Path>,
        models_directory: impl AsRef<Path>,
    ) -> Result<Self, EngineOpenError> {
        let assets = assets_directory.as_ref();
        let models_directory = models_directory.as_ref();
        let mut resources = SharedResources::open(assets.join("dictionary"))?;
        resources.load_zenz_model(models_directory.join("zenzai/model.gguf"))?;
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
        resources.load_lm_typo(&config.lm_typo, assets, models_directory)?;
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

    /// Creates the session manager for one frontend connection.
    pub fn for_connection(&self) -> Engine {
        Engine::new(Arc::clone(&self.resources))
    }

    /// Cancels inference for every connection when the daemon is shutting down.
    pub fn cancel_all_zenz_inference(&self) {
        if let Some(model) = &self.resources.zenz_model {
            model.cancel_all();
        }
    }

    /// Flushes staged learning owned by the shared memory.
    pub fn commit_learning(&self) -> Result<bool, LearningError> {
        match &self.resources.learning_memory {
            Some(memory) => memory.commit(),
            None => Ok(false),
        }
    }
}

/// Session manager owned by a single frontend connection.
///
/// It borrows the process-wide resources (shared with every other connection)
/// and owns only the sessions, the native evaluation cache, and this
/// connection's cancellation scope.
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
    fn new(resources: Arc<SharedResources>) -> Self {
        Self {
            resources,
            sessions: HashMap::new(),
            zenz_evaluator: ZenzEvaluator::default(),
            zenz_cancellation: zenz::ZenzCancellation::default(),
        }
    }

    // Convenience constructors for a single connection. The daemon itself
    // creates a `DaemonRuntime` and derives one engine per connection.
    pub fn open(dictionary_path: impl AsRef<Path>) -> Result<Self, DictionaryError> {
        Ok(DaemonRuntime::open(dictionary_path)?.for_connection())
    }

    pub fn open_with_zenz_model(
        dictionary_path: impl AsRef<Path>,
        model: Box<dyn ZenzLanguageModel + Send>,
    ) -> Result<Self, DictionaryError> {
        Ok(DaemonRuntime::open_with_zenz_model(dictionary_path, model)?.for_connection())
    }

    pub fn open_with_llama(
        dictionary_path: impl AsRef<Path>,
        model_path: impl AsRef<Path>,
    ) -> Result<Self, EngineOpenError> {
        Ok(DaemonRuntime::open_with_llama(dictionary_path, model_path)?.for_connection())
    }

    pub fn open_with_config(
        config: &DaemonConfig,
        assets_directory: impl AsRef<Path>,
        learning_directory: impl AsRef<Path>,
        models_directory: impl AsRef<Path>,
    ) -> Result<Self, EngineOpenError> {
        Ok(DaemonRuntime::open_with_config(
            config,
            assets_directory,
            learning_directory,
            models_directory,
        )?
        .for_connection())
    }

    pub fn open_with_hunspell(
        dictionary_path: impl AsRef<Path>,
        english_dictionary: impl AsRef<Path>,
        greek_dictionary: impl AsRef<Path>,
    ) -> Result<Self, EngineOpenError> {
        Ok(DaemonRuntime::open_with_hunspell(
            dictionary_path,
            english_dictionary,
            greek_dictionary,
        )?
        .for_connection())
    }

    pub fn open_with_learning(
        dictionary_path: impl AsRef<Path>,
        learning_directory: impl AsRef<Path>,
    ) -> Result<Self, EngineOpenError> {
        Ok(
            DaemonRuntime::open_with_learning(dictionary_path, learning_directory)?
                .for_connection(),
        )
    }

    pub fn open_with_emoji(
        dictionary_path: impl AsRef<Path>,
        emoji_dictionary: impl AsRef<Path>,
    ) -> Result<Self, EngineOpenError> {
        Ok(DaemonRuntime::open_with_emoji(dictionary_path, emoji_dictionary)?.for_connection())
    }

    pub fn open_with_conversion_resources(
        dictionary_path: impl AsRef<Path>,
        conversion: &crate::config::ConversionConfig,
    ) -> Result<Self, EngineOpenError> {
        Ok(
            DaemonRuntime::open_with_conversion_resources(dictionary_path, conversion)?
                .for_connection(),
        )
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
                let mut conversion =
                    ConversionSession::with_environment(resources.conversion_environment.clone());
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
                let session = SessionState::new(
                    conversion,
                    resources.default_input_style.clone(),
                    RequestOptions {
                        keyboard_language: resources.default_keyboard_language,
                        ..resources.request_options.clone()
                    },
                    surrounding,
                    request_id,
                );
                self.sessions.insert(session_id.clone(), session);
                state_envelope(request_id, session_id, reset_state(resources))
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
                context.end_session(session, end.commit_composition)
            }
            Payload::RequestTypoCorrections(_) => {
                match context.request_typo_corrections(session, session.conversion.composing()) {
                    Ok(candidates) if !candidates.is_empty() => {
                        session.begin_typo_correction(candidates);
                        Ok(make_state(session, resources, true, String::new(), false))
                    }
                    Ok(_) => {
                        session.exit_typo_correction();
                        Ok(make_state(session, resources, true, String::new(), false))
                    }
                    Err(error) => Err(error),
                }
            }
            Payload::ResetSession(_) => {
                session.reset();
                Ok(reset_state(resources))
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
                    Err(message) => Err(SessionRequestError::validation(
                        Code::InvalidPayload,
                        message,
                    )),
                }
            }
            Payload::SelectCandidate(selection) => {
                if session.typo_overlay.is_some() {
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
                session.exit_typo_correction();
                match context.staged_marked_text(session) {
                    Ok(commit) => {
                        let consumed = !commit.is_empty();
                        session.reset();
                        Ok(make_state(session, resources, consumed, commit, true))
                    }
                    Err(error) => Err(error),
                }
            }
            Payload::StartSession(_) => Err(SessionRequestError::validation(
                Code::InvalidPayload,
                "invalid session request",
            )),
        };
        if let Err(error) = &response
            && !retire
            && !error.preserve_session
        {
            // Processing failures reset the editing state as the protocol
            // specifies; validation-only failures keep it so the frontend can
            // retry without losing the composition.
            session.reset();
        }
        if retire {
            // The ID is unknown from now on and the slot is reclaimed for a
            // later StartSession.
            sessions.remove(&session_id);
        }
        match response {
            Ok(response) => state_envelope(request_id, session_id, response),
            Err(error) => protocol_error(request_id, session_id, error.code, error.message),
        }
    }
}

impl SessionContext<'_> {
    fn request_typo_corrections(
        &self,
        session: &SessionState,
        composing: &ComposingText,
    ) -> SessionRequestResult<Vec<LmTypoCandidate>> {
        if !self.resources.lm_typo_enabled {
            return Err(SessionRequestError::validation(
                Code::InvalidPayload,
                "LM typo correction is disabled",
            ));
        }
        let model = self.resources.lm_typo_ngram.as_deref().ok_or_else(|| {
            SessionRequestError::processing(
                Code::Internal,
                "N-gram model is unavailable for LM typo correction",
            )
        })?;
        match experimental_typo_correction_with_reference(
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
            Err(error) => Err(SessionRequestError::processing(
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

    /// Resolves how a reading is displayed without copying the session.
    ///
    /// Backspace correction only needs a display hint, so it runs a dictionary
    /// conversion from the shared environment instead of cloning the editing
    /// session and repeating a Zenzai burst. Both sides of the comparison use
    /// the same deterministic conversion.
    fn converted_reading(
        &self,
        session: &SessionState,
        reading: &str,
    ) -> SessionRequestResult<String> {
        let mut conversion =
            ConversionSession::with_environment(session.conversion.environment().clone());
        if let Some(memory) = &self.resources.learning_memory
            && let Err(error) = conversion.set_learning_memory(memory.clone())
        {
            return Err(SessionRequestError::processing(
                Code::Internal,
                format!("learning memory initialization failed: {error}"),
            ));
        }
        conversion.insert_str(reading, ConverterInputStyle::Direct, &self.resources.tables);
        let converter = NormalConverter::new(&self.resources.dictionary);
        let options = RequestOptions {
            japanese_prediction: PredictionMode::Disabled,
            foreign_prediction: PredictionMode::Disabled,
            ..session.request_options.clone()
        };
        conversion
            .request(&converter, &self.resources.tables, options)
            .map_err(|error| {
                SessionRequestError::processing(
                    Code::Internal,
                    format!("backspace correction conversion failed: {error}"),
                )
            })?;
        Ok(conversion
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

        // The typo list is an overlay: it temporarily owns the presentation
        // without changing the underlying input mode.
        if session.typo_overlay.is_some() {
            match action {
                protocol::UserAction::Down => {
                    session.move_typo_selection(1);
                    return Ok(make_state(
                        session,
                        self.resources,
                        true,
                        String::new(),
                        false,
                    ));
                }
                protocol::UserAction::Up => {
                    session.move_typo_selection(-1);
                    return Ok(make_state(
                        session,
                        self.resources,
                        true,
                        String::new(),
                        false,
                    ));
                }
                protocol::UserAction::Space if !event.shift => {
                    session.move_typo_selection(1);
                    return Ok(make_state(
                        session,
                        self.resources,
                        true,
                        String::new(),
                        false,
                    ));
                }
                protocol::UserAction::Space => {
                    session.move_typo_selection(-1);
                    return Ok(make_state(
                        session,
                        self.resources,
                        true,
                        String::new(),
                        false,
                    ));
                }
                protocol::UserAction::Enter => {
                    let selection = session
                        .typo_overlay
                        .as_ref()
                        .map_or(0, |overlay| overlay.selection);
                    return self.commit_typo_correction(session, selection);
                }
                protocol::UserAction::Escape => {
                    session.exit_typo_correction();
                    return Ok(make_state(
                        session,
                        self.resources,
                        true,
                        String::new(),
                        false,
                    ));
                }
                _ => session.exit_typo_correction(),
            }
        }

        if action == protocol::UserAction::Input
            && session.mode() == ModeKind::None
            && session.input_language == InputLanguage::Japanese
            && self.resources.input_behavior.option_direct_full_width_input
            && event.option
            && let Some(text) =
                option_direct_input_text(&event, self.resources.input_behavior.type_backslash)
        {
            return Ok(make_state(session, self.resources, true, text, false));
        }

        let normalized = normalize_input_event(&event, self.resources.input_behavior);

        if session.mode() == ModeKind::Unicode {
            return self.handle_unicode_input(session, action, &event);
        }

        if action == protocol::UserAction::StartUnicodeInput {
            return self.enter_unicode_input(session);
        }

        if action == protocol::UserAction::Eisu {
            if session.mode() == ModeKind::Selecting {
                let selected = session.selected_candidate().unwrap_or_default();
                let mut response = self.select_candidate(session, selected)?;
                session.input_language = InputLanguage::English;
                response.input_language = protocol::InputLanguage::English as i32;
                return Ok(response);
            }
            session.input_language = InputLanguage::English;
            return Ok(make_state(
                session,
                self.resources,
                true,
                String::new(),
                false,
            ));
        }

        if action == protocol::UserAction::Kana {
            session.input_language = InputLanguage::Japanese;
            return Ok(make_state(
                session,
                self.resources,
                true,
                String::new(),
                false,
            ));
        }

        if action == protocol::UserAction::Space
            && session.mode() == ModeKind::Composing
            && session.input_language == InputLanguage::English
        {
            session
                .conversion
                .insert_str(" ", ConverterInputStyle::Direct, &self.resources.tables);
            session.segment_surface_count = None;
            session.last_was_backspace = false;
            session.backspace_correction = None;
            session.clear_presentation();
            return Ok(make_state(
                session,
                self.resources,
                true,
                String::new(),
                false,
            ));
        }

        if action == protocol::UserAction::Input
            && session.mode() == ModeKind::None
            && session.input_language == InputLanguage::English
        {
            let input = if event.input.is_empty() {
                normalized.text.clone()
            } else {
                event.input.clone()
            };
            if !input.is_empty() && !input.chars().any(char::is_control) {
                return Ok(make_state(session, self.resources, true, input, false));
            }
        }

        if action == protocol::UserAction::Input
            && session.mode() == ModeKind::Selecting
            && let Some(number) = selection_number(&normalized.text)
        {
            if number == 0 {
                let commit = self.staged_marked_text(session)?;
                session.reset();
                insert_event(
                    session,
                    &event,
                    &normalized.text,
                    &normalized.logical,
                    &self.resources.tables,
                );
                session.input_mode = InputMode::Composing(Default::default());
                self.request_candidates(session)?;
                return Ok(make_state(session, self.resources, true, commit, false));
            }
            let page_start = session.selected_candidate().unwrap_or_default() / 9 * 9;
            let index = page_start + number - 1;
            return self.select_candidate(session, index);
        }

        if session.is_active()
            && let Some(representation_index) = representation_index(action)
        {
            let selected = session
                .selected_candidate()
                .and_then(|index| session.display_candidates.get(index))
                .map(|candidate| candidate.candidate.clone());
            let transformed = session
                .conversion
                .desktop_additional_candidates(selected.as_ref(), &self.resources.tables)
                .into_iter()
                .nth(representation_index)
                .map(|(candidate, _)| candidate);
            let Some(transformed) = transformed else {
                // Desktop representations have a fixed shape; without one
                // there is nothing to commit and the key is still consumed.
                return Ok(make_state(
                    session,
                    self.resources,
                    true,
                    String::new(),
                    false,
                ));
            };
            return self.commit_candidate(session, transformed, ModeKind::Selecting);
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
                    return Ok(make_state(
                        session,
                        self.resources,
                        true,
                        String::new(),
                        true,
                    ));
                }
                session.input_mode = InputMode::Composing(Default::default());
                session.clear_presentation();
                self.request_candidates(session)?;
                // azooKey-Desktop deliberately shows the raw reading immediately after deletion.
                session.set_live_candidate(None);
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
                        session.set_prediction(Some(correction));
                    } else {
                        session.backspace_correction = None;
                    }
                }
                return Ok(make_state(
                    session,
                    self.resources,
                    true,
                    String::new(),
                    false,
                ));
            }
            protocol::UserAction::Escape => return self.handle_escape(session, &event),
            protocol::UserAction::Enter if session.is_active() => {
                if session.mode() == ModeKind::Selecting {
                    let selected = session.selected_candidate().unwrap_or_default();
                    return self.select_candidate(session, selected);
                }
                let commit = self.staged_marked_text(session)?;
                session.reset();
                return Ok(make_state(session, self.resources, true, commit, true));
            }
            protocol::UserAction::Space => return self.handle_space(session, &event),
            protocol::UserAction::Down => return self.handle_down(session, &event),
            protocol::UserAction::Up => {
                if let Some(selecting) = session.selecting() {
                    let selected = selecting.selected;
                    if selected == 0 && selecting.additional_count < 5 {
                        reveal_additional_candidate(session, &self.resources.tables);
                    } else {
                        session.set_selected_candidate(selected.saturating_sub(1));
                    }
                }
                let consumed = session.is_active();
                return Ok(make_state(
                    session,
                    self.resources,
                    consumed,
                    String::new(),
                    false,
                ));
            }
            protocol::UserAction::Left | protocol::UserAction::Right
                if event.shift && session.is_active() =>
            {
                if let Some(selected) = session.selected_candidate()
                    && let Some(candidate) = session.display_candidates.get(selected)
                {
                    let prefix = session
                        .conversion
                        .consumed_surface_count(&candidate.candidate, &self.resources.tables);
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
                session.input_mode = InputMode::Selecting(Default::default());
                session.clear_presentation();
                self.request_candidates(session)?;
                session.set_live_candidate(None);
                return Ok(make_state(
                    session,
                    self.resources,
                    true,
                    String::new(),
                    false,
                ));
            }
            protocol::UserAction::Right if session.mode() == ModeKind::Selecting => {
                let selected = session.selected_candidate().unwrap_or_default();
                return self.select_candidate_with_remainder_mode(
                    session,
                    selected,
                    ModeKind::Selecting,
                );
            }
            protocol::UserAction::Left | protocol::UserAction::Right if session.is_active() => {
                return Ok(make_state(
                    session,
                    self.resources,
                    true,
                    String::new(),
                    false,
                ));
            }
            protocol::UserAction::Tab if session.is_active() => {
                if session.mode() == ModeKind::Composing
                    && let Some(prediction) = session.prediction().cloned()
                {
                    session.last_was_backspace = false;
                    if let Some(candidate) = prediction.candidate {
                        if !session
                            .conversion
                            .accept_prediction_candidate(&candidate, &self.resources.tables)
                        {
                            return Ok(make_state(
                                session,
                                self.resources,
                                true,
                                String::new(),
                                false,
                            ));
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
                return Ok(make_state(
                    session,
                    self.resources,
                    true,
                    String::new(),
                    false,
                ));
            }
            protocol::UserAction::Forget if session.mode() == ModeKind::Selecting => {
                let selected = session.selected_candidate().unwrap_or_default();
                return self.forget_candidate(session, selected);
            }
            protocol::UserAction::Consume => {
                let consumed = session.is_active();
                return Ok(make_state(
                    session,
                    self.resources,
                    consumed,
                    String::new(),
                    false,
                ));
            }
            protocol::UserAction::Input if valid_event_text(&event, &normalized.text) => {
                let commit = if matches!(session.mode(), ModeKind::Previewing | ModeKind::Selecting)
                {
                    self.staged_marked_text(session)?
                } else {
                    String::new()
                };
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
                session.input_mode = InputMode::Composing(Default::default());
                self.request_candidates(session)?;
                return Ok(make_state(session, self.resources, true, commit, false));
            }
            _ => {}
        }
        Ok(make_state(
            session,
            self.resources,
            false,
            String::new(),
            false,
        ))
    }

    fn handle_escape(
        &mut self,
        session: &mut SessionState,
        event: &protocol::KeyEvent,
    ) -> SessionRequestResult<protocol::StateResponse> {
        match session.mode() {
            ModeKind::None => Ok(make_state(
                session,
                self.resources,
                false,
                String::new(),
                false,
            )),
            ModeKind::Composing => {
                session.reset();
                Ok(make_state(
                    session,
                    self.resources,
                    true,
                    String::new(),
                    true,
                ))
            }
            ModeKind::Previewing => {
                session.input_mode = InputMode::Composing(Default::default());
                Ok(make_state(
                    session,
                    self.resources,
                    true,
                    String::new(),
                    false,
                ))
            }
            ModeKind::Selecting => {
                session.input_mode = if self.resources.live_conversion {
                    InputMode::Composing(Default::default())
                } else {
                    InputMode::Previewing
                };
                Ok(make_state(
                    session,
                    self.resources,
                    true,
                    String::new(),
                    false,
                ))
            }
            ModeKind::Unicode => {
                self.handle_unicode_input(session, protocol::UserAction::Escape, event)
            }
        }
    }

    fn handle_space(
        &mut self,
        session: &mut SessionState,
        event: &protocol::KeyEvent,
    ) -> SessionRequestResult<protocol::StateResponse> {
        match session.mode() {
            ModeKind::None => {
                let full_width = session.input_language == InputLanguage::Japanese
                    && event.shift == self.resources.input_behavior.type_half_space;
                let commit = if full_width { "　" } else { " " }.to_owned();
                Ok(make_state(session, self.resources, true, commit, false))
            }
            ModeKind::Composing => {
                session.conversion.insert_composition_separator(
                    session.input_style.clone(),
                    &self.resources.tables,
                );
                session.last_was_backspace = false;
                if self.resources.live_conversion {
                    session.input_mode = InputMode::Selecting(Default::default());
                    self.request_rich_candidates(session)?;
                    session.set_selected_candidate(0);
                } else {
                    session.input_mode = InputMode::Previewing;
                    self.request_candidates(session)?;
                }
                Ok(make_state(
                    session,
                    self.resources,
                    true,
                    String::new(),
                    false,
                ))
            }
            ModeKind::Previewing => {
                self.request_rich_candidates(session)?;
                session.input_mode = InputMode::Selecting(Default::default());
                session.set_selected_candidate(0);
                Ok(make_state(
                    session,
                    self.resources,
                    true,
                    String::new(),
                    false,
                ))
            }
            ModeKind::Selecting => {
                let count = session.display_candidates.len();
                if count > 0 {
                    let selected = session.selected_candidate().unwrap_or_default();
                    let next = if event.shift {
                        selected.saturating_sub(1)
                    } else {
                        (selected + 1).min(count - 1)
                    };
                    session.set_selected_candidate(next);
                }
                Ok(make_state(
                    session,
                    self.resources,
                    true,
                    String::new(),
                    false,
                ))
            }
            ModeKind::Unicode => {
                self.handle_unicode_input(session, protocol::UserAction::Space, event)
            }
        }
    }

    fn handle_down(
        &mut self,
        session: &mut SessionState,
        event: &protocol::KeyEvent,
    ) -> SessionRequestResult<protocol::StateResponse> {
        match session.mode() {
            ModeKind::Composing | ModeKind::Previewing => {
                session.conversion.insert_composition_separator(
                    session.input_style.clone(),
                    &self.resources.tables,
                );
                session.last_was_backspace = false;
                self.request_rich_candidates(session)?;
                session.input_mode = InputMode::Selecting(Default::default());
                session.set_selected_candidate(0);
                Ok(make_state(
                    session,
                    self.resources,
                    true,
                    String::new(),
                    false,
                ))
            }
            ModeKind::Selecting => {
                let count = session.display_candidates.len();
                if count > 0 {
                    let selected = session.selected_candidate().unwrap_or_default();
                    session.set_selected_candidate((selected + 1).min(count - 1));
                }
                Ok(make_state(
                    session,
                    self.resources,
                    true,
                    String::new(),
                    false,
                ))
            }
            ModeKind::None => Ok(make_state(
                session,
                self.resources,
                false,
                String::new(),
                false,
            )),
            ModeKind::Unicode => {
                self.handle_unicode_input(session, protocol::UserAction::Down, event)
            }
        }
    }

    fn enter_unicode_input(
        &mut self,
        session: &mut SessionState,
    ) -> SessionRequestResult<protocol::StateResponse> {
        let mut commit = String::new();
        match session.mode() {
            ModeKind::None | ModeKind::Unicode => {}
            ModeKind::Composing | ModeKind::Previewing => {
                commit = self.staged_marked_text(session)?;
                session.reset();
            }
            ModeKind::Selecting => {
                let selected = session.selected_candidate().unwrap_or_default();
                let candidate = session
                    .display_candidates
                    .get(selected)
                    .map(|candidate| candidate.candidate.clone())
                    .ok_or_else(|| {
                        SessionRequestError::validation(
                            Code::InvalidPayload,
                            "selected candidate is outside the current candidates",
                        )
                    })?;
                commit = self.select_and_stage_learning(session, candidate)?;
                if !session.conversion.composing().is_empty() {
                    commit.push_str(&session.conversion.composing().surface());
                }
                session.reset();
            }
        }
        session.input_mode = InputMode::Unicode(Default::default());
        Ok(make_state(session, self.resources, true, commit, false))
    }

    fn handle_unicode_input(
        &mut self,
        session: &mut SessionState,
        action: protocol::UserAction,
        event: &protocol::KeyEvent,
    ) -> SessionRequestResult<protocol::StateResponse> {
        match action {
            protocol::UserAction::Input => {
                if let Some(unicode) = session.unicode_mut() {
                    unicode.text.extend(
                        event
                            .input
                            .to_ascii_lowercase()
                            .chars()
                            .filter(char::is_ascii_hexdigit),
                    );
                }
                Ok(make_state(
                    session,
                    self.resources,
                    true,
                    String::new(),
                    false,
                ))
            }
            protocol::UserAction::Backspace => {
                let emptied = session
                    .unicode_mut()
                    .is_none_or(|unicode| unicode.text.pop().is_none());
                if emptied {
                    session.reset();
                    return Ok(make_state(
                        session,
                        self.resources,
                        true,
                        String::new(),
                        true,
                    ));
                }
                Ok(make_state(
                    session,
                    self.resources,
                    true,
                    String::new(),
                    false,
                ))
            }
            protocol::UserAction::Enter | protocol::UserAction::Space => {
                let commit = session
                    .unicode_mut()
                    .and_then(|unicode| u32::from_str_radix(&unicode.text, 16).ok())
                    .and_then(char::from_u32)
                    .map(|value| value.to_string())
                    .unwrap_or_default();
                session.reset();
                Ok(make_state(session, self.resources, true, commit, true))
            }
            protocol::UserAction::Escape => {
                session.reset();
                Ok(make_state(
                    session,
                    self.resources,
                    true,
                    String::new(),
                    true,
                ))
            }
            _ => Ok(make_state(
                session,
                self.resources,
                true,
                String::new(),
                false,
            )),
        }
    }

    fn select_candidate(
        &mut self,
        session: &mut SessionState,
        index: usize,
    ) -> SessionRequestResult<protocol::StateResponse> {
        self.select_candidate_with_remainder_mode(session, index, ModeKind::Previewing)
    }

    fn select_candidate_with_remainder_mode(
        &mut self,
        session: &mut SessionState,
        index: usize,
        remainder_mode: ModeKind,
    ) -> SessionRequestResult<protocol::StateResponse> {
        let selected = session
            .display_candidates
            .get(index)
            .map(|candidate| candidate.candidate.clone())
            .ok_or_else(|| {
                SessionRequestError::validation(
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
        remainder_mode: ModeKind,
    ) -> SessionRequestResult<protocol::StateResponse> {
        let commit = self.select_and_stage_learning(session, selected)?;
        let mut left_context = session.surrounding.left.clone().unwrap_or_default();
        left_context.push_str(&commit);
        session.clear_presentation();
        session.last_was_backspace = false;
        session.backspace_correction = None;
        if !session.conversion.composing().is_empty() {
            session.segment_surface_count = None;
            session.input_mode = mode_for(remainder_mode);
            if let Err(error) =
                self.request_candidates_with_context(session, true, Some(&left_context))
            {
                // The selection is already committed and learned. Losing it
                // because the remainder could not be converted would discard
                // text the application must receive, so drop the remainder
                // state and report the commit with a clean session instead.
                eprintln!(
                    "beankey-daemon: remainder conversion after commit failed ({:?}): {}",
                    error.code, error.message
                );
                session.reset();
                return Ok(make_state(session, self.resources, true, commit, true));
            }
        } else {
            session.input_mode = InputMode::None;
        }
        let reset = session.conversion.composing().is_empty();
        Ok(make_state(session, self.resources, true, commit, reset))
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
                SelectionError::CandidateOutOfRange { .. } => SessionRequestError::validation(
                    Code::InvalidPayload,
                    format!("candidate selection failed: {error}"),
                ),
                SelectionError::Learning(_) => SessionRequestError::processing(
                    Code::Internal,
                    format!("candidate selection failed: {error}"),
                ),
            })
    }

    /// Stages learning for the candidate the presentation is about to commit.
    ///
    /// Every commit path shares this so an implicit commit, digit `0`,
    /// `CommitComposition`, and `EndSession` record the same selection `Enter`
    /// does.
    fn staged_marked_text(&mut self, session: &mut SessionState) -> SessionRequestResult<String> {
        let committed = current_marked_text(session, &self.resources.tables);
        self.stage_learning(session, &committed)?;
        Ok(committed)
    }

    fn stage_learning(
        &mut self,
        session: &mut SessionState,
        marked_text: &str,
    ) -> SessionRequestResult<()> {
        let candidate = if let Some(selecting) = session.selecting() {
            session
                .display_candidates
                .get(selecting.selected)
                .map(|candidate| candidate.candidate.clone())
        } else {
            session
                .live_candidate()
                .filter(|candidate| candidate.text == marked_text)
                .or_else(|| {
                    session.display_candidates.iter().find_map(|candidate| {
                        (candidate.remainder.is_empty() && candidate.candidate.text == marked_text)
                            .then_some(&candidate.candidate)
                    })
                })
                .cloned()
        };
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
            .typo_overlay
            .as_ref()
            .and_then(|overlay| overlay.candidates.get(index))
            .map(|correction| correction.converted_text.clone())
            .ok_or_else(|| {
                SessionRequestError::validation(
                    Code::InvalidPayload,
                    format!("typo correction index {index} is outside the current candidates"),
                )
            })?;
        session.reset();
        Ok(make_state(session, self.resources, true, commit, true))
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
                SessionRequestError::validation(
                    Code::InvalidPayload,
                    format!("candidate index {index} is outside the current candidates"),
                )
            })?;
        session
            .conversion
            .forget_learning(&candidate)
            .map_err(|error| {
                SessionRequestError::processing(
                    Code::Internal,
                    format!("learning memory forget failed: {error}"),
                )
            })?;
        session.set_selected_candidate(0);
        session.set_live_candidate(None);
        self.request_candidates(session)?;
        Ok(make_state(
            session,
            self.resources,
            true,
            String::new(),
            false,
        ))
    }

    fn reset_learning(
        &mut self,
        session: &mut SessionState,
    ) -> SessionRequestResult<protocol::StateResponse> {
        session.conversion.reset_learning().map_err(|error| {
            SessionRequestError::processing(
                Code::Internal,
                format!("learning memory reset failed: {error}"),
            )
        })?;
        session.set_selected_candidate(0);
        session.set_live_candidate(None);
        if !session.conversion.composing().is_empty() {
            self.request_candidates(session)?;
        }
        Ok(make_state(
            session,
            self.resources,
            true,
            String::new(),
            false,
        ))
    }

    /// Ends one session, preserving any committed text even when learning
    /// staging or the flush fails.
    fn end_session(
        &mut self,
        session: &mut SessionState,
        commit_composition: bool,
    ) -> SessionRequestResult<protocol::StateResponse> {
        session.exit_typo_correction();
        let commit = if commit_composition {
            let committed = current_marked_text(session, &self.resources.tables);
            if let Err(error) = self.stage_learning(session, &committed) {
                eprintln!(
                    "beankey-daemon: learning staging failed on session end: {}; the displayed text is still committed",
                    error.message
                );
            }
            committed
        } else {
            String::new()
        };
        let learning = session.conversion.commit_learning();
        let consumed = !commit.is_empty();
        session.reset();
        if let Err(error) = learning {
            if commit.is_empty() {
                return Err(SessionRequestError::processing(
                    Code::Internal,
                    format!("learning memory commit failed: {error}"),
                ));
            }
            // The application must still receive the text the user committed;
            // dropping it here would silently lose input.
            eprintln!("beankey-daemon: learning memory commit failed on session end: {error}");
        }
        Ok(make_state(session, self.resources, consumed, commit, true))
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
        let mut conversion = std::mem::take(&mut session.conversion);
        let result = if segment_request {
            conversion.with_segment_request(&self.resources.tables, |conversion| {
                self.request_candidates_for_active_target(
                    conversion,
                    session,
                    request_rich_candidates,
                    left_context,
                )
            })
        } else {
            self.request_candidates_for_active_target(
                &mut conversion,
                session,
                request_rich_candidates,
                left_context,
            )
        };
        session.conversion = conversion;
        if segment_request && result.is_ok() {
            for candidate in &mut session.display_candidates {
                candidate.remainder = session
                    .conversion
                    .remaining_after_candidate(&candidate.candidate, &self.resources.tables);
            }
        }
        result
    }

    fn request_candidates_for_active_target(
        &mut self,
        conversion: &mut ConversionSession,
        session: &mut SessionState,
        request_rich_candidates: bool,
        left_context: Option<&str>,
    ) -> SessionRequestResult<()> {
        conversion.refresh_learning().map_err(|error| {
            SessionRequestError::processing(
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
                let outcome = convert(
                    conversion,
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
                    Some(conversion.request_zenz_prediction(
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
                let result = conversion.finalize_zenz_request_with_prediction_override(
                    &converter,
                    &self.resources.tables,
                    session.request_options.clone(),
                    outcome.candidates,
                    prediction_override,
                )?;
                Ok((result, outcome.evaluated))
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
                conversion.discard_zenz_inference_state();
                None
            }
            Some(Err(error)) => {
                return Err(SessionRequestError::processing(
                    Code::Internal,
                    format!("Zenz candidate generation failed: {error}"),
                ));
            }
            None => None,
        };
        let (result, evaluated_candidate) = if let Some(result) = zenz_result {
            result
        } else {
            let result = conversion
                .request(
                    &converter,
                    &self.resources.tables,
                    session.request_options.clone(),
                )
                .map_err(|error| {
                    SessionRequestError::processing(
                        Code::Internal,
                        format!("candidate generation failed: {error}"),
                    )
                })?;
            (result, None)
        };
        let live_candidate = if self.resources.live_conversion
            && session.mode() == ModeKind::Composing
            && session.input_language == InputLanguage::Japanese
            && session.segment_surface_count.is_none()
            && conversion.composing().is_at_end()
            && !session.last_was_backspace
            && conversion.composing().surface_graphemes().len() > 1
        {
            result.main_results.first().cloned()
        } else {
            None
        };
        let candidates = if session.segment_surface_count.is_some() {
            result.main_results.clone()
        } else {
            conversion.desktop_candidates(&result, &self.resources.tables)
        };
        session.display_candidates = candidates
            .into_iter()
            .map(|candidate| {
                let remainder =
                    conversion.remaining_after_candidate(&candidate, &self.resources.tables);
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
                conversion
                    .remaining_after_candidate(preview, &self.resources.tables)
                    .is_empty()
            })
            .and_then(|preview| {
                session.display_candidates.iter().position(|candidate| {
                    candidate.candidate.text == preview.text
                        && candidate.candidate.composing_count == preview.composing_count
                })
            });
        if let Some(selecting) = session.selecting_mut() {
            selecting.additional_count = 0;
        }
        session.set_prediction(input_prediction(session, conversion, &result));
        if let Some(live_candidate) = &live_candidate
            && let Some(index) = session.display_candidates.iter().position(|candidate| {
                candidate.candidate.text == live_candidate.text
                    && candidate.candidate.composing_count == live_candidate.composing_count
            })
        {
            session.set_selected_candidate(index);
        }
        session.set_live_candidate(live_candidate);
        Ok(())
    }
}

/// Maps the five representation keys onto the fixed desktop representation
/// order. Returns `None` for every other action.
fn representation_index(action: protocol::UserAction) -> Option<usize> {
    match action {
        protocol::UserAction::HalfWidthRoman => Some(0),
        protocol::UserAction::FullWidthRoman => Some(1),
        protocol::UserAction::HalfWidthKatakana => Some(2),
        protocol::UserAction::Katakana => Some(3),
        protocol::UserAction::Hiragana => Some(4),
        _ => None,
    }
}

fn mode_for(kind: ModeKind) -> InputMode {
    match kind {
        ModeKind::None => InputMode::None,
        ModeKind::Composing => InputMode::Composing(Default::default()),
        ModeKind::Previewing => InputMode::Previewing,
        ModeKind::Selecting => InputMode::Selecting(Default::default()),
        ModeKind::Unicode => InputMode::Unicode(Default::default()),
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
