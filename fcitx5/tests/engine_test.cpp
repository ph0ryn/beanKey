#include "engine.h"
#include "fixtures.h"

#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <unistd.h>

#include <fcitx-utils/capabilityflags.h>
#include <fcitx-utils/key.h>
#include <fcitx-utils/keysym.h>
#include <fcitx/candidatelist.h>
#include <fcitx/event.h>
#include <fcitx/inputcontext.h>
#include <fcitx/inputcontextmanager.h>
#include <fcitx/inputmethodentry.h>
#include <fcitx/inputpanel.h>
#include <fcitx/instance.h>
#include <fcitx/statusarea.h>

#include <algorithm>
#include <array>
#include <atomic>
#include <cstdint>
#include <cstdlib>
#include <cstring>
#include <iostream>
#include <map>
#include <mutex>
#include <string>
#include <thread>
#include <utility>
#include <vector>

#include "beankey.pb.h"

namespace {

using beankey::test::readFrame;
using beankey::test::writeFrame;
using beankey::test::TestInputContext;

bool report(bool condition, const char *message) {
  if (!condition) {
    std::cerr << message << '\n';
  }
  return condition;
}

struct Session {
  std::string preedit;
  bool english = false;
  bool typo = false;
  int typoSelection = 0;
  std::vector<std::pair<std::string, std::string>> typos;
  beankey::v2::StateResponse normal;
};

struct Recorded {
  std::mutex mutex;
  std::vector<uint32_t> selectedTypos;
  std::vector<uint32_t> selectedCandidates;
  int forwardedDown = 0;
  int forwardedUpOrSpace = 0;
  int forwardedEnter = 0;
  int forwardedEscape = 0;
  std::vector<std::string> forwardedInputs;
  beankey::v2::SurroundingText lastSurrounding;
  int typoRequests = 0;
};

beankey::v2::Envelope responseFor(const beankey::v2::Envelope &request) {
  beankey::v2::Envelope response;
  response.set_protocol_version(beankey::Client::kProtocolVersion);
  response.set_request_id(request.request_id());
  response.set_session_id(request.session_id());
  return response;
}

beankey::v2::StateResponse *stateResponse(beankey::v2::Envelope &response) {
  return response.mutable_response()->mutable_state_response();
}

void addCandidates(beankey::v2::StateResponse *state) {
  for (int index = 0; index < 10; ++index) {
    auto *candidate = state->add_candidates();
    candidate->set_index(index);
    candidate->set_text(index == 0 ? "司会"
                                   : "Candidate " + std::to_string(index + 1));
    candidate->set_annotation(index == 0 ? "noun" : "");
    candidate->set_is_regular(true);
  }
}

void addTypoCandidates(beankey::v2::StateResponse *state,
                       const Session &session) {
  for (std::size_t index = 0; index < session.typos.size(); ++index) {
    auto *candidate = state->add_candidates();
    candidate->set_index(static_cast<std::uint32_t>(index));
    candidate->set_text(session.typos[index].first);
    candidate->set_annotation(session.typos[index].second);
    candidate->set_is_regular(false);
  }
  state->set_selected_candidate(session.typoSelection);
  state->set_candidate_window(beankey::v2::CANDIDATE_WINDOW_TYPO_CORRECTION);
  state->set_input_state(beankey::v2::INPUT_STATE_TYPO_CORRECTION);
  state->set_consumed(true);
}

void fillNormalState(Session &session, beankey::v2::StateResponse *state) {
  state->set_consumed(true);
  state->set_input_state(beankey::v2::INPUT_STATE_COMPOSING);
  state->set_candidate_window(beankey::v2::CANDIDATE_WINDOW_HIDDEN);
  state->set_selected_candidate(-1);
  state->set_preedit(session.preedit);
  state->set_preedit_cursor(
      static_cast<std::uint32_t>(session.preedit.size()));
  session.normal = *state;
}

// A scripted daemon that owns every state transition, including typo mode.
bool serve(int connection, Recorded &recorded) {
  using beankey::v2::Envelope;
  using beankey::v2::Request;
  std::map<std::string, Session> sessions;
  std::map<std::string, std::uint64_t> requestIds;
  std::string payload;
  while (!(payload = readFrame(connection)).empty()) {
    Envelope request;
    if (!request.ParseFromString(payload) ||
        request.body_case() != Envelope::kRequest ||
        request.protocol_version() != beankey::Client::kProtocolVersion) {
      return false;
    }
    const auto &body = request.request();
    auto &last = requestIds[request.session_id()];
    if (request.request_id() != last + 1) {
      return false;
    }
    last = request.request_id();
    auto response = responseFor(request);
    auto &session = sessions[request.session_id()];
    switch (body.payload_case()) {
    case Request::kStartSession: {
      auto *state = stateResponse(response);
      state->set_reset(true);
      state->set_consumed(false);
      state->set_lm_typo_available(true);
      state->set_learning_available(true);
      state->set_learning_writable(true);
      state->set_input_state(beankey::v2::INPUT_STATE_NONE);
      state->set_candidate_window(beankey::v2::CANDIDATE_WINDOW_HIDDEN);
      session = Session{};
      session.normal = *state;
      break;
    }
    case Request::kRequestTypoCorrections: {
      const int count = ++recorded.typoRequests;
      if (count == 6) {
        // An empty refresh restores the previous normal presentation.
        session.typo = false;
        response.mutable_response()->mutable_state_response()->CopyFrom(
            session.normal);
        break;
      }
      session.typo = true;
      session.typoSelection = 0;
      session.typos.clear();
      const int candidates = count == 2 ? 10 : 12;
      for (int index = 0; index < candidates; ++index) {
        session.typos.emplace_back("候補" + std::to_string(index),
                                   "訂正" + std::to_string(index));
      }
      auto *state = stateResponse(response);
      *state = session.normal;
      state->clear_candidates();
      addTypoCandidates(state, session);
      break;
    }
    case Request::kSelectCandidate: {
      const auto index = body.select_candidate().index();
      if (session.typo) {
        if (index >= session.typos.size()) {
          response.mutable_response()->mutable_protocol_error()->set_code(
              beankey::v2::ProtocolError::CODE_INVALID_PAYLOAD);
          session.typo = false;
          session.preedit.clear();
          break;
        }
        std::lock_guard lock(recorded.mutex);
        recorded.selectedTypos.push_back(index);
        auto *state = stateResponse(response);
        state->set_consumed(true);
        state->set_commit(session.typos[index].first);
        state->set_reset(true);
        state->set_input_state(beankey::v2::INPUT_STATE_NONE);
        state->set_candidate_window(beankey::v2::CANDIDATE_WINDOW_HIDDEN);
        session = Session{};
        break;
      }
      std::lock_guard lock(recorded.mutex);
      recorded.selectedCandidates.push_back(index);
      auto *state = stateResponse(response);
      state->set_consumed(true);
      state->set_commit(session.preedit);
      state->set_reset(true);
      state->set_candidate_window(beankey::v2::CANDIDATE_WINDOW_HIDDEN);
      session = Session{};
      break;
    }
    case Request::kForgetCandidate: {
      auto *state = stateResponse(response);
      state->set_consumed(true);
      state->set_preedit(session.preedit);
      state->set_preedit_cursor(
          static_cast<std::uint32_t>(session.preedit.size()));
      state->set_input_state(beankey::v2::INPUT_STATE_SELECTING);
      state->set_candidate_window(beankey::v2::CANDIDATE_WINDOW_SELECTING);
      state->set_selected_candidate(0);
      auto *candidate = state->add_candidates();
      candidate->set_text("司会");
      candidate->set_index(0);
      candidate->set_is_regular(true);
      break;
    }
    case Request::kResetLearning: {
      auto *state = stateResponse(response);
      state->set_consumed(true);
      session.normal = *state;
      break;
    }
    case Request::kResetSession: {
      session = Session{};
      auto *state = stateResponse(response);
      state->set_consumed(true);
      state->set_reset(true);
      state->set_input_state(beankey::v2::INPUT_STATE_NONE);
      state->set_candidate_window(beankey::v2::CANDIDATE_WINDOW_HIDDEN);
      session.normal = *state;
      break;
    }
    case Request::kEndSession: {
      session = Session{};
      auto *state = stateResponse(response);
      state->set_consumed(true);
      state->set_reset(true);
      state->set_input_state(beankey::v2::INPUT_STATE_NONE);
      state->set_candidate_window(beankey::v2::CANDIDATE_WINDOW_HIDDEN);
      session.normal = *state;
      break;
    }
    case Request::kKeyEvent: {
      const auto &key = body.key_event();
      {
        std::lock_guard lock(recorded.mutex);
        recorded.lastSurrounding = key.surrounding_text();
      }
      const auto action = key.action();
      if (action == beankey::v2::USER_ACTION_ESCAPE) {
        std::lock_guard lock(recorded.mutex);
        ++recorded.forwardedEscape;
      }
      if (action == beankey::v2::USER_ACTION_ENTER) {
        std::lock_guard lock(recorded.mutex);
        ++recorded.forwardedEnter;
      }
      if (action == beankey::v2::USER_ACTION_DOWN) {
        std::lock_guard lock(recorded.mutex);
        ++recorded.forwardedDown;
      }
      if (action == beankey::v2::USER_ACTION_UP ||
          action == beankey::v2::USER_ACTION_SPACE) {
        std::lock_guard lock(recorded.mutex);
        ++recorded.forwardedUpOrSpace;
      }
      if (action == beankey::v2::USER_ACTION_INPUT) {
        std::lock_guard lock(recorded.mutex);
        recorded.forwardedInputs.push_back(key.input());
      }

      if (session.typo &&
          (action == beankey::v2::USER_ACTION_DOWN ||
           action == beankey::v2::USER_ACTION_UP ||
           action == beankey::v2::USER_ACTION_SPACE)) {
        const bool forward =
            action == beankey::v2::USER_ACTION_DOWN ||
            (action == beankey::v2::USER_ACTION_SPACE && !key.shift());
        if (session.typos.empty()) {
          session.typoSelection = 0;
        } else if (forward) {
          session.typoSelection = std::min<int>(
              session.typoSelection + 1,
              static_cast<int>(session.typos.size()) - 1);
        } else {
          session.typoSelection =
              std::max<int>(session.typoSelection - 1, 0);
        }
        auto *state = stateResponse(response);
        *state = session.normal;
        state->clear_candidates();
        addTypoCandidates(state, session);
        break;
      }
      if (session.typo && action == beankey::v2::USER_ACTION_ENTER) {
        auto *state = stateResponse(response);
        state->set_consumed(true);
        state->set_commit(session.typos[session.typoSelection].first);
        state->set_reset(true);
        state->set_input_state(beankey::v2::INPUT_STATE_NONE);
        state->set_candidate_window(beankey::v2::CANDIDATE_WINDOW_HIDDEN);
        session = Session{};
        break;
      }
      if (session.typo && action == beankey::v2::USER_ACTION_ESCAPE) {
        session.typo = false;
        auto *state = stateResponse(response);
        state->CopyFrom(session.normal);
        break;
      }
      if (session.typo) {
        // Any other key leaves typo mode and applies to the normal session.
        session.typo = false;
      }

      auto *state = stateResponse(response);
      if (action == beankey::v2::USER_ACTION_EISU) {
        session.english = true;
        state->set_consumed(true);
        state->set_input_state(beankey::v2::INPUT_STATE_NONE);
        state->set_candidate_window(beankey::v2::CANDIDATE_WINDOW_HIDDEN);
        session.normal = *state;
        break;
      }
      if (action == beankey::v2::USER_ACTION_KANA) {
        session.english = false;
        state->set_consumed(true);
        state->set_input_state(beankey::v2::INPUT_STATE_NONE);
        state->set_candidate_window(beankey::v2::CANDIDATE_WINDOW_HIDDEN);
        session.normal = *state;
        break;
      }
      if (action == beankey::v2::USER_ACTION_INPUT) {
        if (key.input() == "v") {
          session.preedit = "かな";
          state->set_consumed(true);
          state->set_preedit(session.preedit);
          state->set_preedit_cursor(2);
          state->set_highlighted_preedit_length(2);
          state->set_input_state(beankey::v2::INPUT_STATE_PREVIEWING);
          state->set_candidate_window(beankey::v2::CANDIDATE_WINDOW_PREVIEW);
          state->set_selected_candidate(0);
          auto *candidate = state->add_candidates();
          candidate->set_text(session.preedit);
          candidate->set_index(0);
          candidate->set_is_regular(true);
          session.normal = *state;
          break;
        }
        if (key.input() == "e") {
          response.mutable_response()->mutable_protocol_error()->set_code(
              beankey::v2::ProtocolError::CODE_INVALID_PAYLOAD);
          response.mutable_response()->mutable_protocol_error()->set_message(
              "synthetic session error");
          break;
        }
        if (key.input() == "x") {
          response.set_request_id(request.request_id() + 1);
          state->set_consumed(true);
          break;
        }
        if (key.input() == "p") {
          session.preedit = "くだし";
          state->set_consumed(true);
          state->set_input_state(beankey::v2::INPUT_STATE_COMPOSING);
          state->set_preedit(session.preedit);
          state->set_preedit_cursor(3);
          state->set_candidate_window(beankey::v2::CANDIDATE_WINDOW_HIDDEN);
          state->set_selected_candidate(-1);
          state->mutable_prediction()->set_display_text("下さい");
          session.normal = *state;
          break;
        }
        if (key.input() == "b") {
          session.preedit = "「」";
          state->set_consumed(true);
          state->set_preedit(session.preedit);
          state->set_preedit_cursor(2);
          state->set_highlighted_preedit_length(2);
          state->set_input_state(beankey::v2::INPUT_STATE_SELECTING);
          state->set_candidate_window(beankey::v2::CANDIDATE_WINDOW_SELECTING);
          state->set_selected_candidate(0);
          auto *candidate = state->add_candidates();
          candidate->set_text("「」");
          candidate->set_index(0);
          candidate->set_is_regular(true);
          session.normal = *state;
          break;
        }
        if (session.english) {
          session.preedit += key.input();
        } else {
          session.preedit = "かな";
        }
        state->set_consumed(true);
        state->set_preedit(session.preedit);
        state->set_preedit_cursor(
            static_cast<std::uint32_t>(session.preedit.size()));
        state->set_highlighted_preedit_length(1);
        state->set_input_state(beankey::v2::INPUT_STATE_SELECTING);
        state->set_candidate_window(beankey::v2::CANDIDATE_WINDOW_SELECTING);
        state->set_selected_candidate(0);
        addCandidates(state);
        state->mutable_prediction()->set_display_text("今日");
        session.normal = *state;
        break;
      }
      if (action == beankey::v2::USER_ACTION_TAB) {
        session.preedit = "ください";
        state->set_consumed(true);
        state->set_preedit(session.preedit);
        state->set_preedit_cursor(4);
        state->set_input_state(beankey::v2::INPUT_STATE_COMPOSING);
        state->set_candidate_window(beankey::v2::CANDIDATE_WINDOW_HIDDEN);
        state->set_selected_candidate(-1);
        session.normal = *state;
        break;
      }
      if (action == beankey::v2::USER_ACTION_UP) {
        state->set_consumed(true);
        state->set_preedit("Candidate 9");
        state->set_preedit_cursor(11);
        state->set_highlighted_preedit_length(11);
        state->set_input_state(beankey::v2::INPUT_STATE_SELECTING);
        state->set_candidate_window(beankey::v2::CANDIDATE_WINDOW_SELECTING);
        state->set_selected_candidate(8);
        addCandidates(state);
        session.normal = *state;
        break;
      }
      if (action == beankey::v2::USER_ACTION_ENTER) {
        state->set_consumed(true);
        state->set_commit(session.preedit);
        state->set_reset(true);
        state->set_input_state(beankey::v2::INPUT_STATE_NONE);
        state->set_candidate_window(beankey::v2::CANDIDATE_WINDOW_HIDDEN);
        session = Session{};
        break;
      }
      fillNormalState(session, state);
      break;
    }
    default:
      return false;
    }
    if (response.response().payload_case() ==
        beankey::v2::Response::kStateResponse) {
      auto *state = response.mutable_response()->mutable_state_response();
      state->set_lm_typo_available(true);
      state->set_learning_available(true);
      state->set_learning_writable(true);
    }
    if (!writeFrame(connection, response.SerializeAsString())) {
      return false;
    }
  }
  return true;
}

} // namespace

int main() {
  std::array<char, 64> directoryTemplate{};
  std::strcpy(directoryTemplate.data(), "/tmp/beankey-engine-test.XXXXXX");
  const char *runtimeDirectory = mkdtemp(directoryTemplate.data());
  if (!report(runtimeDirectory != nullptr,
              "failed to create runtime directory")) {
    return 1;
  }
  const std::string beanKeyDirectory =
      std::string(runtimeDirectory) + "/beankey";
  if (!report(mkdir(beanKeyDirectory.c_str(), 0700) == 0,
              "failed to create beankey runtime directory")) {
    return 1;
  }
  const std::string socketPath = beanKeyDirectory + "/daemon.sock";
  if (!report(setenv("XDG_RUNTIME_DIR", runtimeDirectory, 1) == 0,
              "failed to set runtime directory")) {
    return 1;
  }

  const int listener = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
  sockaddr_un address{};
  address.sun_family = AF_UNIX;
  std::memcpy(address.sun_path, socketPath.c_str(), socketPath.size() + 1);
  if (!report(listener >= 0, "failed to create daemon socket") ||
      !report(bind(listener, reinterpret_cast<const sockaddr *>(&address),
                   sizeof(address)) == 0,
              "failed to bind daemon socket") ||
      !report(listen(listener, 1) == 0, "failed to listen on daemon socket")) {
    return 1;
  }

  Recorded recorded;
  bool serverValid = true;
  std::thread server([listener, &recorded, &serverValid] {
    for (int phase = 0; phase < 2; ++phase) {
      const int connection =
          accept4(listener, nullptr, nullptr, SOCK_CLOEXEC);
      if (connection < 0) {
        serverValid = false;
        break;
      }
      serverValid = serve(connection, recorded) && serverValid;
      close(connection);
    }
    close(listener);
  });

  bool valid = true;
  {
    char argument0[] = "beankey-engine-test";
    char argument1[] = "--disable=all";
    char *arguments[] = {argument0, argument1};
    fcitx::Instance instance(2, arguments);
    valid =
        report(instance.initialized(), "Fcitx instance did not initialize") &&
        valid;
    valid = report(unsetenv("XDG_STATE_HOME") == 0 && unsetenv("HOME") == 0,
                   "failed to clear state directory variables") &&
            valid;
    fcitx::BeanKeyEngine engine(&instance);
    TestInputContext inputContext(instance.inputContextManager());
    inputContext.setCapabilityFlags(fcitx::CapabilityFlag::Preedit);
    fcitx::InputMethodEntry entry("beankey", "beanKey", "ja", "beankey");

    const auto press = [&](fcitx::Key key) {
      fcitx::KeyEvent event(&inputContext, key);
      engine.keyEvent(entry, event);
      return event.accepted();
    };

    fcitx::FocusInEvent activateEvent(&inputContext);
    engine.activate(entry, activateEvent);
    const auto statusActions =
        inputContext.statusArea().actions(fcitx::StatusGroup::InputMethod);
    valid = report(!statusActions.empty() &&
                       statusActions.front()->shortText(&inputContext) ==
                           "Reset learning",
                   "learning reset is not exposed in the Fcitx status area") &&
            valid;
    const auto hasShortText = [&](const char *text) {
      return std::any_of(statusActions.begin(), statusActions.end(),
                         [&](fcitx::Action *action) {
                           return action->shortText(&inputContext) == text;
                         });
    };
    valid = report(statusActions.size() == 3 &&
                       hasShortText("Setup Zenzai model") &&
                       hasShortText("Setup typo correction model"),
                   "model setup actions are not exposed in the Fcitx status "
                   "area") &&
            valid;

    valid = report(press(fcitx::Key(FcitxKey_a)),
                   "consumed printable key was not accepted") &&
            valid;
    valid = report(inputContext.inputPanel().clientPreedit().toString() ==
                       "かな",
                   "daemon preedit did not reach Fcitx") &&
            valid;
    valid = report(inputContext.inputPanel().auxDown().toString() == "→ 今日",
                   "prediction did not reach the Fcitx auxiliary UI") &&
            valid;
    const auto candidates = inputContext.inputPanel().candidateList();
    valid = report(candidates && candidates->size() == 9,
                   "daemon candidates did not reach Fcitx") &&
            valid;
    valid = report(candidates && candidates->layoutHint() ==
                                     fcitx::CandidateLayoutHint::Vertical,
                   "daemon candidates did not request a vertical layout") &&
            valid;
    if (candidates && candidates->size() == 9) {
      valid = report(candidates->candidate(0).comment().toString() == "noun",
                     "candidate annotation did not reach Fcitx") &&
              valid;
    }
    for (const auto &shortcut : {
             fcitx::Key(FcitxKey_a, fcitx::KeyState::Super),
             fcitx::Key(FcitxKey_period, fcitx::KeyState::Super),
             fcitx::Key(FcitxKey_1, fcitx::KeyState::Super),
             fcitx::Key(FcitxKey_1, fcitx::KeyState::Meta),
             fcitx::Key(FcitxKey_1, fcitx::KeyState::Hyper),
             fcitx::Key(fcitx::KeySym(FcitxKey_j),
                        {fcitx::KeyState::Ctrl, fcitx::KeyState::Super})}) {
      fcitx::KeyEvent shortcutEvent(&inputContext, shortcut);
      engine.keyEvent(entry, shortcutEvent);
      valid = report(!shortcutEvent.accepted() &&
                         inputContext.inputPanel().clientPreedit().toString() ==
                             "かな" &&
                         inputContext.inputPanel().candidateList() == candidates,
                     "system shortcut changed the IME session or candidate UI") &&
              valid;
    }

    auto *actionable = candidates ? candidates->toActionable() : nullptr;
    valid = report(actionable != nullptr,
                   "candidate actions are not reachable from Fcitx") &&
            valid;
    const auto candidateActions =
        actionable ? actionable->candidateActions(candidates->candidate(0))
                   : std::vector<fcitx::CandidateAction>{};
    const auto forgetAction = std::find_if(
        candidateActions.begin(), candidateActions.end(),
        [](const auto &action) { return action.text() == "Forget"; });
    const auto typoAction = std::find_if(
        candidateActions.begin(), candidateActions.end(),
        [](const auto &action) { return action.text() == "Correct typos"; });
    valid = report(forgetAction != candidateActions.end(),
                   "regular candidate has no forget action") &&
            valid;
    valid = report(typoAction != candidateActions.end(),
                   "enabled LM typo correction has no candidate action") &&
            valid;
    if (typoAction != candidateActions.end()) {
      actionable->triggerAction(candidates->candidate(0), typoAction->id());
    }

    const auto typoList = inputContext.inputPanel().candidateList();
    valid = report(typoList && typoList->size() == 9,
                   "daemon typo corrections did not reach the candidate UI") &&
            valid;
    valid = report(typoList && typoList->layoutHint() ==
                                   fcitx::CandidateLayoutHint::Vertical,
                   "typo corrections did not request a vertical layout") &&
            valid;
    if (typoList && typoList->size() == 9) {
      valid = report(typoList->candidate(0).text().toString() == "候補0" &&
                         typoList->candidate(0).comment().toString() == "訂正0",
                     "typo rows must show the converted text and its reading") &&
              valid;
      valid = report(typoList->cursorIndex() == 0,
                     "typo window did not start at its first row") &&
              valid;
      auto *typoActions = typoList->toActionable();
      valid = report(typoActions &&
                         !typoActions->hasAction(typoList->candidate(0)),
                     "typo corrections must not expose candidate actions") &&
              valid;
    }

    valid = report(press(fcitx::Key(FcitxKey_Down)),
                   "typo Down was not accepted") &&
            valid;
    valid = report(inputContext.inputPanel().candidateList() &&
                       inputContext.inputPanel()
                               .candidateList()
                               ->cursorIndex() == 1,
                   "typo Down did not reach the daemon-owned selection") &&
            valid;
    valid = report(press(fcitx::Key(FcitxKey_space)),
                   "typo Space was not accepted") &&
            valid;
    valid = report(inputContext.inputPanel().candidateList() &&
                       inputContext.inputPanel()
                               .candidateList()
                               ->cursorIndex() == 2,
                   "typo Space did not advance the daemon selection") &&
            valid;
    valid = report(press(fcitx::Key(FcitxKey_space, fcitx::KeyState::Shift)),
                   "typo Shift+Space was not accepted") &&
            valid;
    valid = report(inputContext.inputPanel().candidateList() &&
                       inputContext.inputPanel()
                               .candidateList()
                               ->cursorIndex() == 1,
                   "typo Shift+Space did not move backward") &&
            valid;
    valid = report(press(fcitx::Key(FcitxKey_Up)),
                   "typo Up was not accepted") &&
            valid;
    valid = report(inputContext.inputPanel().candidateList() &&
                       inputContext.inputPanel()
                               .candidateList()
                               ->cursorIndex() == 0,
                   "typo Up did not move backward") &&
            valid;
    valid = report(press(fcitx::Key(FcitxKey_Up)),
                   "typo clamped Up was not accepted") &&
            valid;
    valid = report(inputContext.inputPanel().candidateList() &&
                       inputContext.inputPanel()
                               .candidateList()
                               ->cursorIndex() == 0,
                   "typo Up did not clamp at zero") &&
            valid;

    const auto committedBeforeDigit = inputContext.committed();
    valid = report(press(fcitx::Key(FcitxKey_2)),
                   "typo digit selection was not accepted") &&
            valid;
    valid = report(inputContext.committed() == committedBeforeDigit + "候補1" &&
                       !inputContext.inputPanel().candidateList(),
                   "typo digit did not commit the absolute correction once") &&
            valid;

    valid = report(press(fcitx::Key(FcitxKey_a)),
                   "second input was not accepted") &&
            valid;
    valid = report(engine.state(&inputContext)->requestTypoCorrections(),
                   "manual typo request failed") &&
            valid;
    valid = report(press(fcitx::Key(FcitxKey_Down)) &&
                       press(fcitx::Key(FcitxKey_Return)),
                   "typo Enter navigation was not accepted") &&
            valid;
    valid = report(inputContext.committed() ==
                       committedBeforeDigit + "候補1候補1",
                   "typo Enter did not commit the highlighted correction") &&
            valid;

    valid = report(press(fcitx::Key(FcitxKey_a)),
                   "input before typo Escape was not accepted") &&
            valid;
    valid = report(engine.state(&inputContext)->requestTypoCorrections(),
                   "typo request before Escape failed") &&
            valid;
    valid = report(press(fcitx::Key(FcitxKey_Escape)),
                   "typo Escape was not accepted") &&
            valid;
    valid = report(inputContext.inputPanel().clientPreedit().toString() ==
                       "かな" &&
                       inputContext.inputPanel().candidateList() &&
                       inputContext.inputPanel()
                               .candidateList()
                               ->candidate(0)
                               .text()
                               .toString() == "司会",
                   "typo Escape did not restore the normal presentation") &&
            valid;

    valid = report(press(fcitx::Key(FcitxKey_a)),
                   "input before ordinary typo key was not accepted") &&
            valid;
    valid = report(engine.state(&inputContext)->requestTypoCorrections(),
                   "typo request before ordinary key failed") &&
            valid;
    valid = report(press(fcitx::Key(FcitxKey_b)),
                   "ordinary key in typo mode was not accepted") &&
            valid;
    valid = report(inputContext.inputPanel().clientPreedit().toString() == "「」" &&
                       inputContext.inputPanel().candidateList() &&
                       inputContext.inputPanel()
                               .candidateList()
                               ->candidate(0)
                               .text()
                               .toString() == "「」",
                   "ordinary key did not exit typo mode and apply once") &&
            valid;
    valid = report(press(fcitx::Key(FcitxKey_Return)),
                   "bracket commit was not accepted") &&
            valid;

    valid = report(press(fcitx::Key(FcitxKey_a)),
                   "input before empty typo refresh was not accepted") &&
            valid;
    valid = report(engine.state(&inputContext)->requestTypoCorrections() &&
                       engine.state(&inputContext)->requestTypoCorrections(),
                   "empty typo refresh failed") &&
            valid;
    valid = report(inputContext.inputPanel().candidateList() &&
                       inputContext.inputPanel()
                               .candidateList()
                               ->candidate(0)
                               .text()
                               .toString() == "司会",
                   "empty typo response did not restore the normal rows") &&
            valid;

    // Preview rows are not digit-selectable: `1` must become text input.
    valid = report(press(fcitx::Key(FcitxKey_v)),
                   "preview input was not accepted") &&
            valid;
    valid = report(inputContext.inputPanel().candidateList() &&
                       inputContext.inputPanel().candidateList()->size() == 1,
                   "preview row did not reach Fcitx") &&
            valid;
    std::size_t selectedBeforePreviewDigit = 0;
    {
      std::lock_guard lock(recorded.mutex);
      selectedBeforePreviewDigit = recorded.selectedCandidates.size();
    }
    valid = report(press(fcitx::Key(FcitxKey_1)),
                   "preview digit was not accepted") &&
            valid;
    {
      std::lock_guard lock(recorded.mutex);
      valid = report(recorded.selectedCandidates.size() ==
                         selectedBeforePreviewDigit,
                     "a preview digit must not select a candidate") &&
              valid;
      valid = report(!recorded.forwardedInputs.empty() &&
                         recorded.forwardedInputs.back() == "1",
                     "a preview digit must be forwarded as text input") &&
              valid;
    }

    // Local stale rows are ignored without touching the shared connection.
    valid = report(!engine.state(&inputContext)->selectCandidate(999),
                   "a stale local candidate index was sent to the daemon") &&
            valid;
    valid = report(press(fcitx::Key(FcitxKey_a)),
                   "stale candidate handling broke the live session") &&
            valid;
    valid = report(inputContext.inputPanel().clientPreedit().toString() ==
                       "かな",
                   "stale candidate handling lost the active session") &&
            valid;

    // A correlated session error resets only this session.
    valid = report(!press(fcitx::Key(FcitxKey_e)),
                   "a session protocol error consumed the key") &&
            valid;
    valid = report(inputContext.inputPanel().clientPreedit().empty() &&
                       !inputContext.inputPanel().candidateList(),
                   "a session protocol error left stale composition") &&
            valid;
    valid = report(press(fcitx::Key(FcitxKey_a)),
                   "the same context could not start a fresh session") &&
            valid;
    valid = report(inputContext.inputPanel().clientPreedit().toString() ==
                       "かな",
                   "a correlated session error invalidated the shared client") &&
            valid;

    // Surrounding text is bounded around the selection before IPC.
    std::string document;
    for (int index = 0; index < 3000; ++index)
      document += "あ";
    inputContext.surroundingText().setText(document, 2000, 1500);
    inputContext.updateSurroundingText();
    valid = report(press(fcitx::Key(FcitxKey_a)),
                   "input with large surrounding text was not accepted") &&
            valid;
    {
      std::lock_guard lock(recorded.mutex);
      valid = report(recorded.lastSurrounding.available() &&
                         recorded.lastSurrounding.text().size() == 7572 &&
                         recorded.lastSurrounding.cursor() == 1524 &&
                         recorded.lastSurrounding.anchor() == 1024,
                     "surrounding text was not bounded and rebased") &&
              valid;
    }

    // A selection wider than the bound omits surrounding text entirely.
    std::string largeDocument;
    for (int index = 0; index < 5000; ++index)
      largeDocument += "あ";
    inputContext.surroundingText().setText(largeDocument, 4000, 0);
    inputContext.updateSurroundingText();
    valid = report(press(fcitx::Key(FcitxKey_a)),
                   "input with an oversized selection was not accepted") &&
            valid;
    {
      std::lock_guard lock(recorded.mutex);
      valid = report(!recorded.lastSurrounding.available() &&
                         recorded.lastSurrounding.text().empty(),
                     "an oversized selection must omit surrounding text") &&
              valid;
    }

    // A transport failure disconnects the shared client and clears the UI.
    const auto committedBeforeFailure = inputContext.committed();
    valid = report(!press(fcitx::Key(FcitxKey_x)),
                   "a mismatched daemon response consumed the key") &&
            valid;
    valid = report(inputContext.inputPanel().clientPreedit().empty() &&
                       !inputContext.inputPanel().candidateList(),
                   "a transport failure left stale UI") &&
            valid;
    valid = report(inputContext.committed() == committedBeforeFailure,
                   "a transport failure duplicated a commit") &&
            valid;

    // The next key reconnects and starts a clean session on the shared client.
    valid = report(press(fcitx::Key(FcitxKey_a)),
                   "the first key after reconnecting was lost") &&
            valid;
    valid = report(inputContext.inputPanel().clientPreedit().toString() ==
                       "かな",
                   "the recovered session did not compose") &&
            valid;

    // A client without inline preedit support gets the panel preedit only, so
    // the composition is never rendered twice.
    inputContext.setCapabilityFlags(fcitx::CapabilityFlag::NoFlag);
    valid = report(press(fcitx::Key(FcitxKey_a)),
                   "input without inline preedit support was not accepted") &&
            valid;
    valid = report(inputContext.inputPanel().preedit().toString() == "かな" &&
                       inputContext.inputPanel().clientPreedit().empty(),
                   "a non-inline client must receive only the panel preedit") &&
            valid;
    inputContext.setCapabilityFlags(fcitx::CapabilityFlag::Preedit);

    fcitx::InputContextEvent switchEvent(
        &inputContext, fcitx::EventType::InputContextSwitchInputMethod);
    engine.deactivate(entry, switchEvent);
    valid = report(inputContext.inputPanel().clientPreedit().empty() &&
                       !inputContext.inputPanel().candidateList() &&
                       inputContext.inputPanel().auxDown().empty(),
                   "deactivation retained local UI") &&
            valid;
  }

  server.join();
  valid = report(serverValid, "addon sent an unexpected IPC request") && valid;
  {
    std::lock_guard lock(recorded.mutex);
    valid = report(recorded.forwardedDown == 2 && recorded.forwardedEnter == 2 &&
                       recorded.forwardedEscape == 1 &&
                       recorded.forwardedUpOrSpace >= 4,
                   "typo navigation was not forwarded exactly once per key") &&
            valid;
    valid = report(recorded.selectedTypos ==
                       std::vector<std::uint32_t>({1}),
                   "digit selection did not send the absolute typo index") &&
            valid;
    valid = report(recorded.selectedCandidates.empty(),
                   "a preview digit selected an ordinary candidate") &&
            valid;
  }
  valid = report(unlink(socketPath.c_str()) == 0,
                 "failed to remove daemon socket") &&
          valid;
  valid = report(rmdir(beanKeyDirectory.c_str()) == 0,
                 "failed to remove beankey runtime directory") &&
          valid;
  valid = report(rmdir(runtimeDirectory) == 0,
                 "failed to remove runtime directory") &&
          valid;
  return valid ? 0 : 1;
}
