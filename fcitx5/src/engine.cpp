#include "engine.h"

#include "key_event.h"

#include <fcitx-utils/capabilityflags.h>
#include <fcitx-utils/key.h>
#include <fcitx-utils/keysym.h>
#include <fcitx-utils/log.h>
#include <fcitx-utils/misc.h>
#include <fcitx-utils/textformatflags.h>
#include <fcitx-utils/utf8.h>
#include <fcitx/candidatelist.h>
#include <fcitx/event.h>
#include <fcitx/inputcontext.h>
#include <fcitx/inputcontextmanager.h>
#include <fcitx/inputpanel.h>
#include <fcitx/instance.h>
#include <fcitx/statusarea.h>
#include <fcitx/surroundingtext.h>
#include <fcitx/text.h>
#include <fcitx/userinterfacemanager.h>

#include <sys/stat.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

#include <algorithm>
#include <array>
#include <atomic>
#include <cerrno>
#include <cstring>
#include <cstdlib>
#include <memory>
#include <string>
#include <utility>
#include <vector>

namespace fcitx {
namespace {

constexpr std::uint32_t kCandidatePageSize = 9;
// Maximum Unicode scalar values kept on either side of the selection.
constexpr std::size_t kSurroundingWindow = 1024;
// A selection wider than these limits would defeat the bounded window, so the
// surrounding text is omitted entirely instead of serializing a huge span.
constexpr std::size_t kSurroundingSelectionCharacters = 2048;
constexpr std::size_t kSurroundingSelectionBytes = 4096;

std::atomic<std::uint64_t> nextSessionId{1};

std::string absoluteEnvironmentPath(const char *name) {
  const char *value = std::getenv(name);
  if (value == nullptr || value[0] != '/') {
    return {};
  }
  return value;
}

std::string runtimeRootPath() {
  return absoluteEnvironmentPath("XDG_RUNTIME_DIR");
}

std::string configFilePath() {
  auto configRoot = absoluteEnvironmentPath("XDG_CONFIG_HOME");
  if (configRoot.empty()) {
    const auto home = absoluteEnvironmentPath("HOME");
    if (home.empty()) {
      return BEANKEY_CONFIG_PATH;
    }
    configRoot = home + "/.config";
  }
  const auto userConfig = configRoot + "/beankey/config.toml";
  struct stat status {};
  // Preserve invalid user configuration (including dangling links) so the
  // daemon reports the error instead of silently using system settings.
  if (lstat(userConfig.c_str(), &status) == 0 || errno != ENOENT) {
    return userConfig;
  }
  return BEANKEY_CONFIG_PATH;
}

std::string learningDirectoryPath() {
  auto stateRoot = absoluteEnvironmentPath("XDG_STATE_HOME");
  if (stateRoot.empty()) {
    const auto home = absoluteEnvironmentPath("HOME");
    if (home.empty()) {
      return {};
    }
    stateRoot = home + "/.local/state";
  }
  return stateRoot + "/beankey/learning";
}

std::string modelsDirectoryPath() {
  auto dataRoot = absoluteEnvironmentPath("XDG_DATA_HOME");
  if (dataRoot.empty()) {
    const auto home = absoluteEnvironmentPath("HOME");
    if (home.empty()) {
      return {};
    }
    dataRoot = home + "/.local/share";
  }
  return dataRoot + "/beankey/models";
}

// Runs the fixed-path CLI without searching PATH. Returns the exit status, or
// a negative errno when the process could not be started or awaited.
int runSetupCommand(const std::string &cliPath, const std::string &target) {
  std::string executable = cliPath;
  std::string command = "setup";
  std::string subject = target;
  std::array<char *, 4> argv{executable.data(), command.data(), subject.data(),
                             nullptr};
  const pid_t pid = ::fork();
  if (pid < 0) {
    return -errno;
  }
  if (pid == 0) {
    // Only async-signal-safe calls are allowed between fork and exec.
    ::execv(executable.c_str(), argv.data());
    ::_exit(127);
  }
  int status = 0;
  while (::waitpid(pid, &status, 0) < 0) {
    if (errno != EINTR) {
      return -errno;
    }
  }
  if (WIFEXITED(status)) {
    return WEXITSTATUS(status);
  }
  return WIFSIGNALED(status) ? 128 + WTERMSIG(status) : -EIO;
}

std::string socketPath(const std::string &runtimeRoot) {
  return runtimeRoot.empty() ? std::string{}
                             : runtimeRoot + "/beankey/daemon.sock";
}

std::size_t characterCount(const std::string &text) {
  return text.empty() ? 0 : utf8::length(text);
}

int byteOffset(const std::string &text, std::size_t characterOffset) {
  if (text.empty() || characterOffset == 0) {
    return 0;
  }
  const auto clamped = std::min(characterOffset, characterCount(text));
  return static_cast<int>(utf8::ncharByteLength(text.begin(), clamped));
}

// Digit keys only select rows for windows the daemon marked as selectable.
// Preview rows are ordinary text input targets, as on macOS.
class BeanKeyCandidateList final : public CommonCandidateList {
public:
  explicit BeanKeyCandidateList(bool digitSelection)
      : digitSelection_(digitSelection) {}

  bool digitSelection() const { return digitSelection_; }

private:
  bool digitSelection_;
};

std::unique_ptr<BeanKeyCandidateList>
makeCandidateList(bool digitSelection) {
  auto candidates = std::make_unique<BeanKeyCandidateList>(digitSelection);
  candidates->setPageSize(kCandidatePageSize);
  candidates->setLayoutHint(CandidateLayoutHint::Vertical);
  return candidates;
}

class BeanKeyCandidateWord final : public CandidateWord {
public:
  BeanKeyCandidateWord(std::uint32_t index, std::string text,
                       std::string annotation, bool regularCandidate,
                       BeanKeyState *state)
      : CandidateWord(Text(std::move(text))), index_(index),
        regularCandidate_(regularCandidate), state_(state) {
    if (!annotation.empty()) {
      setComment(Text(std::move(annotation)));
    }
  }

  void select(InputContext *) const override {
    state_->selectCandidate(index_);
  }

  std::uint32_t index() const { return index_; }
  bool regularCandidate() const { return regularCandidate_; }
  void forget() const { state_->forgetCandidate(index_); }
  void requestTypoCorrections() const { state_->requestTypoCorrections(); }

private:
  std::uint32_t index_;
  bool regularCandidate_;
  BeanKeyState *state_;
};

class BeanKeyCandidateActions final : public ActionableCandidateList {
public:
  BeanKeyCandidateActions(bool learningWritable, bool lmTypoAvailable)
      : learningWritable_(learningWritable), lmTypoAvailable_(lmTypoAvailable) {
  }

  bool hasAction(const CandidateWord &candidate) const override {
    const auto *word = dynamic_cast<const BeanKeyCandidateWord *>(&candidate);
    return word != nullptr && word->regularCandidate() &&
           (learningWritable_ || lmTypoAvailable_);
  }

  std::vector<CandidateAction>
  candidateActions(const CandidateWord &candidate) const override {
    if (!hasAction(candidate)) {
      return {};
    }
    std::vector<CandidateAction> actions;
    if (learningWritable_) {
      CandidateAction forget;
      forget.setId(kForgetAction);
      forget.setText("Forget");
      forget.setIcon("edit-delete");
      actions.push_back(std::move(forget));
    }
    if (lmTypoAvailable_) {
      CandidateAction typo;
      typo.setId(kTypoCorrectionAction);
      typo.setText("Correct typos");
      typo.setIcon("tools-check-spelling");
      actions.push_back(std::move(typo));
    }
    return actions;
  }

  void triggerAction(const CandidateWord &candidate, int id) override {
    const auto *word = dynamic_cast<const BeanKeyCandidateWord *>(&candidate);
    if (word != nullptr && word->regularCandidate() && id == kForgetAction &&
        learningWritable_) {
      word->forget();
    } else if (word != nullptr && word->regularCandidate() &&
               id == kTypoCorrectionAction && lmTypoAvailable_) {
      word->requestTypoCorrections();
    }
  }

private:
  static constexpr int kForgetAction = 0;
  static constexpr int kTypoCorrectionAction = 1;
  bool learningWritable_;
  bool lmTypoAvailable_;
};

} // namespace

BeanKeyState::BeanKeyState(InputContext *inputContext, BeanKeyEngine *engine)
    : inputContext_(inputContext), engine_(engine) {}

BeanKeyState::~BeanKeyState() = default;

bool BeanKeyState::focusIn() {
  return start();
}

void BeanKeyState::focusOut(bool commitComposition) {
  invalidateStaleSession();
  if (started_ && engine_->client().connected()) {
    // Commit and end in one bounded request, matching the macOS lifecycle.
    auto request = envelope();
    request.mutable_request()->mutable_end_session()->set_commit_composition(
        commitComposition);
    static_cast<void>(send(std::move(request)));
  }
  started_ = false;
  sessionId_.clear();
  clearUi();
}

bool BeanKeyState::processKey(KeyEvent &event) {
  if (event.isRelease()) {
    return false;
  }
  beankey::v2::KeyEvent key;
  beankey::populateKeyEvent(event, &key);
  if (key.action() == beankey::v2::USER_ACTION_UNSPECIFIED) {
    return false;
  }
  if (!start()) {
    return false;
  }

  const auto candidateList = inputContext_->inputPanel().candidateList();
  const int selection = event.key().digitSelection();
  if (selection >= 0) {
    const auto *selectable =
        dynamic_cast<const BeanKeyCandidateList *>(candidateList.get());
    if (selectable != nullptr && selectable->digitSelection() &&
        selection < selectable->size()) {
      if (const auto *word =
              dynamic_cast<const BeanKeyCandidateWord *>(
                  &selectable->candidate(selection))) {
        return selectCandidate(word->index());
      }
    }
  }

  auto request = envelope();
  auto *keyEvent = request.mutable_request()->mutable_key_event();
  *keyEvent = std::move(key);
  fillSurroundingText(keyEvent->mutable_surrounding_text());
  return send(std::move(request));
}

bool BeanKeyState::selectCandidate(std::uint32_t index) {
  if (!start()) {
    return false;
  }
  if (!candidateIndices_.contains(index)) {
    // A stale row from a previous state: ignore it without touching the shared
    // connection or the daemon session.
    return false;
  }
  auto request = envelope();
  request.mutable_request()->mutable_select_candidate()->set_index(index);
  return send(std::move(request));
}

bool BeanKeyState::forgetCandidate(std::uint32_t index) {
  if (!start()) {
    return false;
  }
  if (!candidateIndices_.contains(index)) {
    return false;
  }
  auto request = envelope();
  request.mutable_request()->mutable_forget_candidate()->set_index(index);
  return send(std::move(request));
}

bool BeanKeyState::resetLearning() {
  if (!start()) {
    return false;
  }
  auto request = envelope();
  request.mutable_request()->mutable_reset_learning();
  return send(std::move(request));
}

bool BeanKeyState::requestTypoCorrections() {
  if (!start()) {
    return false;
  }
  auto request = envelope();
  request.mutable_request()->mutable_request_typo_corrections();
  return send(std::move(request));
}

bool BeanKeyState::learningAvailable() const { return learningAvailable_; }

bool BeanKeyState::learningWritable() const { return learningWritable_; }

void BeanKeyState::reset() {
  invalidateStaleSession();
  if (!started_) {
    clearUi();
    return;
  }
  auto request = envelope();
  request.mutable_request()->mutable_reset_session();
  static_cast<void>(send(std::move(request)));
}

bool BeanKeyState::start() {
  invalidateStaleSession();
  if (started_) {
    return true;
  }
  clearUi();
  if (!engine_->ensureConnected()) {
    return false;
  }
  connectionGeneration_ = engine_->connectionGeneration_;
  sessionId_ = std::to_string(nextSessionId.fetch_add(1));
  nextRequestId_ = 1;
  auto request = envelope();
  fillSurroundingText(
      request.mutable_request()->mutable_start_session()->mutable_surrounding_text());
  const auto response =
      engine_->client().request(request, engine_->requestTimeout());
  if (handleFailure(response)) {
    sessionId_.clear();
    return false;
  }
  const auto *state = stateOf(response);
  if (state == nullptr) {
    sessionId_.clear();
    failConnection();
    return false;
  }
  started_ = true;
  static_cast<void>(apply(*state));
  return true;
}

bool BeanKeyState::send(beankey::v2::Envelope request) {
  const auto response =
      engine_->client().request(request, engine_->requestTimeout());
  if (handleFailure(response)) {
    return false;
  }
  const auto *state = stateOf(response);
  if (state == nullptr) {
    failConnection();
    return false;
  }
  return apply(*state);
}

bool BeanKeyState::handleFailure(const beankey::ClientResponse &response) {
  if (response.ok()) {
    return false;
  }
  if (response.kind == beankey::ClientErrorKind::Protocol &&
      !response.connectionLevel) {
    // A correlated session error only invalidates this session. Other input
    // contexts keep using the shared connection.
    discardSession();
  } else {
    failConnection();
  }
  return true;
}

const beankey::v2::StateResponse *
BeanKeyState::stateOf(const beankey::ClientResponse &response) const {
  if (!response.ok() || !response.envelope.has_value()) {
    return nullptr;
  }
  const auto &envelope = *response.envelope;
  if (envelope.body_case() != beankey::v2::Envelope::kResponse) {
    return nullptr;
  }
  const auto &body = envelope.response();
  if (body.payload_case() != beankey::v2::Response::kStateResponse) {
    return nullptr;
  }
  return &body.state_response();
}

bool BeanKeyState::apply(const beankey::v2::StateResponse &state) {
  lmTypoAvailable_ = state.lm_typo_available();
  learningAvailable_ = state.learning_available();
  learningWritable_ = state.learning_writable();
  engine_->syncLearningAction(inputContext_);
  if (!state.commit().empty()) {
    inputContext_->commitString(state.commit());
  }

  candidateIndices_.clear();
  const auto window = state.candidate_window();
  // Typo corrections share the sliding, digit-selectable window with normal
  // candidate selection; the daemon owns which list is active.
  const bool selecting =
      window == beankey::v2::CANDIDATE_WINDOW_SELECTING ||
      window == beankey::v2::CANDIDATE_WINDOW_TYPO_CORRECTION;
  auto candidates = makeCandidateList(selecting);
  if (selecting) {
    candidates->setSelectionKey(Key::keyListFromString("1 2 3 4 5 6 7 8 9"));
  }
  candidates->setActionableImpl(std::make_unique<BeanKeyCandidateActions>(
      learningWritable_, lmTypoAvailable_));
  selectedCandidate_ = state.selected_candidate();
  const int candidateCount = state.candidates_size();
  if (!selecting || candidateCount == 0) {
    candidateWindowStart_ = 0;
  } else if (selectedCandidate_ >= 0) {
    const auto windowEnd =
        candidateWindowStart_ + static_cast<int>(kCandidatePageSize);
    if (selectedCandidate_ < candidateWindowStart_) {
      candidateWindowStart_ = selectedCandidate_;
    } else if (selectedCandidate_ >= windowEnd) {
      candidateWindowStart_ =
          selectedCandidate_ - static_cast<int>(kCandidatePageSize) + 1;
    }
    // The daemon may shrink the list while the window is retained, so the
    // first row must stay inside the current candidate count.
    candidateWindowStart_ =
        std::clamp<std::int32_t>(candidateWindowStart_, 0, candidateCount - 1);
  } else if (candidateWindowStart_ >= candidateCount) {
    // Without a selection, keeping an out-of-range start would render an empty
    // list after the candidates shrank.
    candidateWindowStart_ = 0;
  }
  const auto candidateWindowEnd =
      candidateWindowStart_ + static_cast<int>(kCandidatePageSize);
  for (int index = 0; index < state.candidates_size(); ++index) {
    const auto &candidate = state.candidates(index);
    candidateIndices_.insert(candidate.index());
    if ((selecting && index >= candidateWindowStart_ &&
         index < candidateWindowEnd) ||
        (!selecting && index == 0)) {
      candidates->append<BeanKeyCandidateWord>(
          candidate.index(), candidate.text(), candidate.annotation(),
          candidate.is_regular(), this);
    }
  }
  if (selectedCandidate_ >= 0 && selectedCandidate_ < state.candidates_size()) {
    candidates->setGlobalCursorIndex(selectedCandidate_ -
                                     candidateWindowStart_);
  }

  auto &panel = inputContext_->inputPanel();
  const bool clientPreedit =
      inputContext_->capabilityFlags().test(CapabilityFlag::Preedit);
  if (state.preedit().empty()) {
    panel.setPreedit(Text());
    panel.setClientPreedit(Text());
  } else {
    Text preedit;
    const auto highlighted = std::min<std::size_t>(
        state.highlighted_preedit_length(), characterCount(state.preedit()));
    const auto highlightedBytes = byteOffset(state.preedit(), highlighted);
    if (highlightedBytes > 0) {
      preedit.append(state.preedit().substr(0, highlightedBytes),
                     TextFormatFlag::HighLight);
    }
    if (static_cast<std::size_t>(highlightedBytes) < state.preedit().size()) {
      preedit.append(state.preedit().substr(highlightedBytes),
                     TextFormatFlag::Underline);
    }
    preedit.setCursor(byteOffset(state.preedit(), state.preedit_cursor()));
    if (clientPreedit) {
      // The client renders the composition inline; drawing it in the panel too
      // would show the same preedit twice.
      panel.setClientPreedit(preedit);
      panel.setPreedit(Text());
    } else {
      panel.setPreedit(preedit);
      panel.setClientPreedit(Text());
    }
  }
  if (window == beankey::v2::CANDIDATE_WINDOW_HIDDEN ||
      candidates->size() == 0) {
    panel.setCandidateList(nullptr);
  } else {
    panel.setCandidateList(std::move(candidates));
  }
  if (state.has_prediction()) {
    panel.setAuxDown(Text("→ " + state.prediction().display_text()));
  } else {
    panel.setAuxDown(Text());
  }
  if (state.reset() && state.preedit().empty() &&
      state.candidates_size() == 0) {
    panel.reset();
  }
  inputContext_->updatePreedit();
  inputContext_->updateUserInterface(UserInterfaceComponent::InputPanel);
  return state.consumed();
}

void BeanKeyState::fillSurroundingText(
    beankey::v2::SurroundingText *surrounding) const {
  const auto &source = inputContext_->surroundingText();
  surrounding->set_available(source.isValid());
  if (!source.isValid()) {
    return;
  }
  const std::string text = source.text();
  const auto characters = characterCount(text);
  const auto cursor = std::min<std::size_t>(source.cursor(), characters);
  const auto anchor = std::min<std::size_t>(source.anchor(), characters);
  const auto selectionStart = std::min(cursor, anchor);
  const auto selectionEnd = std::max(cursor, anchor);
  const auto selectionStartByte = byteOffset(text, selectionStart);
  const auto selectionEndByte = byteOffset(text, selectionEnd);
  // Omitting an oversized selection matches macOS and guarantees that the
  // frame stays far below the 1 MiB limit even when the selection is huge.
  if (selectionEnd - selectionStart > kSurroundingSelectionCharacters ||
      static_cast<std::size_t>(selectionEndByte - selectionStartByte) >
          kSurroundingSelectionBytes) {
    surrounding->set_available(false);
    return;
  }
  // Bound the frame to a window around the selection. Large documents would
  // otherwise exceed the 1 MiB IPC limit.
  const auto startCharacter =
      selectionStart > kSurroundingWindow
          ? selectionStart - kSurroundingWindow
          : 0;
  const auto endCharacter =
      std::min(characters, selectionEnd + kSurroundingWindow);
  surrounding->set_text(text.substr(byteOffset(text, startCharacter),
                                    byteOffset(text, endCharacter) -
                                        byteOffset(text, startCharacter)));
  surrounding->set_cursor(static_cast<std::uint32_t>(cursor - startCharacter));
  surrounding->set_anchor(static_cast<std::uint32_t>(anchor - startCharacter));
}

void BeanKeyState::clearUi() {
  candidateIndices_.clear();
  selectedCandidate_ = -1;
  candidateWindowStart_ = 0;
  lmTypoAvailable_ = false;
  learningAvailable_ = false;
  learningWritable_ = false;
  engine_->syncLearningAction(inputContext_);
  inputContext_->inputPanel().reset();
  inputContext_->updatePreedit();
  inputContext_->updateUserInterface(UserInterfaceComponent::InputPanel);
}

void BeanKeyState::invalidateStaleSession() {
  if (started_ && (connectionGeneration_ != engine_->connectionGeneration_ ||
                   !engine_->client().connected())) {
    started_ = false;
    sessionId_.clear();
    clearUi();
  }
}

void BeanKeyState::discardSession() {
  started_ = false;
  sessionId_.clear();
  clearUi();
}

void BeanKeyState::failConnection() {
  engine_->invalidateConnection();
  started_ = false;
  sessionId_.clear();
  clearUi();
}

beankey::v2::Envelope BeanKeyState::envelope() {
  beankey::v2::Envelope request;
  request.set_protocol_version(beankey::Client::kProtocolVersion);
  request.set_request_id(nextRequestId_++);
  request.set_session_id(sessionId_);
  return request;
}

BeanKeyEngineOptions::BeanKeyEngineOptions()
    : daemonPath(BEANKEY_DAEMON_PATH), startupTimeout(std::chrono::seconds(30)),
      startupPollInterval(std::chrono::milliseconds(25)),
      startupRetryDelay(std::chrono::seconds(1)) {}

BeanKeyEngine::BeanKeyEngine(Instance *instance, BeanKeyEngineOptions options)
    : instance_(instance), options_(std::move(options)),
      runtimeRoot_(runtimeRootPath()),
      learningDirectory_(learningDirectoryPath()),
      modelsDirectory_(modelsDirectoryPath()),
      client_(std::make_shared<beankey::Client>(socketPath(runtimeRoot_))),
      factory_([this](InputContext &inputContext) {
        return new BeanKeyState(&inputContext, this);
      }) {
  preparationDispatcher_.attach(&instance_->eventLoop());
  instance_->inputContextManager().registerProperty("beanKeyState", &factory_);
  resetLearningAction_.setIcon("edit-clear-history");
  resetLearningAction_.setShortText("Reset learning");
  resetLearningAction_.setLongText("Clear all beanKey learning data");
  resetLearningAction_.connect<SimpleAction::Activated>(
      [this](InputContext *inputContext) {
        state(inputContext)->resetLearning();
      });
  resetLearningAction_.registerAction("beankey-reset-learning",
                                      &instance_->userInterfaceManager());
  setupZenzaiAction_.setShortText("Setup Zenzai model");
  setupZenzaiAction_.setLongText(
      "Download and install the Zenzai conversion model");
  setupZenzaiAction_.connect<SimpleAction::Activated>(
      [this](InputContext *) { setupModel("zenzai", zenzaiSetupRunning_); });
  setupZenzaiAction_.registerAction("beankey-setup-zenzai",
                                    &instance_->userInterfaceManager());
  setupLmTypoAction_.setShortText("Setup typo correction model");
  setupLmTypoAction_.setLongText(
      "Download and install the typo correction model");
  setupLmTypoAction_.connect<SimpleAction::Activated>(
      [this](InputContext *) { setupModel("lm-typo", lmTypoSetupRunning_); });
  setupLmTypoAction_.registerAction("beankey-setup-lm-typo",
                                    &instance_->userInterfaceManager());
}

BeanKeyEngine::~BeanKeyEngine() {
  // A callback posted from the preparation thread checks this first, so it
  // can never reach a destroyed engine even if it was already queued.
  alive_->store(false);
  preparationThread_.request_stop();
  if (preparationThread_.joinable()) {
    preparationThread_.join();
  }
  preparationDispatcher_.detach();
}

void BeanKeyEngine::syncLearningAction(InputContext *inputContext) {
  const auto actions =
      inputContext->statusArea().actions(StatusGroup::InputMethod);
  if (state(inputContext)->learningAvailable()) {
    if (std::find(actions.begin(), actions.end(), &resetLearningAction_) ==
        actions.end()) {
      inputContext->statusArea().addAction(StatusGroup::InputMethod,
                                           &resetLearningAction_);
    }
  } else {
    inputContext->statusArea().removeAction(&resetLearningAction_);
  }
}

void BeanKeyEngine::syncSetupActions(InputContext *inputContext) {
  const auto actions =
      inputContext->statusArea().actions(StatusGroup::InputMethod);
  for (auto *action : {&setupZenzaiAction_, &setupLmTypoAction_}) {
    if (std::find(actions.begin(), actions.end(), action) == actions.end()) {
      inputContext->statusArea().addAction(StatusGroup::InputMethod, action);
    }
  }
}

void BeanKeyEngine::activate(const InputMethodEntry &,
                             InputContextEvent &event) {
  state(event.inputContext())->focusIn();
  syncLearningAction(event.inputContext());
  syncSetupActions(event.inputContext());
}

void BeanKeyEngine::deactivate(const InputMethodEntry &,
                               InputContextEvent &event) {
  state(event.inputContext())
      ->focusOut(event.type() == EventType::InputContextSwitchInputMethod);
  event.inputContext()->statusArea().removeAction(&setupZenzaiAction_);
  event.inputContext()->statusArea().removeAction(&setupLmTypoAction_);
}

void BeanKeyEngine::keyEvent(const InputMethodEntry &, KeyEvent &event) {
  if (state(event.inputContext())->processKey(event)) {
    event.filterAndAccept();
  }
}

void BeanKeyEngine::reset(const InputMethodEntry &, InputContextEvent &event) {
  state(event.inputContext())->reset();
}

BeanKeyState *BeanKeyEngine::state(InputContext *inputContext) {
  return inputContext->propertyFor(&factory_);
}

beankey::Client &BeanKeyEngine::client() { return *client_; }

bool BeanKeyEngine::ensureConnected() {
  if (runtimeRoot_.empty()) {
    return false;
  }
  if (client_->connected()) {
    return true;
  }
  if (preparing_ || std::chrono::steady_clock::now() < retryAfter_) {
    return false;
  }
  // Keep an already-running daemon's first key synchronous, but never wait here.
  if (client_->tryConnect()) {
    ++connectionGeneration_;
    return true;
  }
  if (learningDirectory_.empty() || modelsDirectory_.empty()) {
    return false;
  }
  preparing_ = true;
  // This waits only for Fcitx's intermediate launcher, not daemon readiness.
  startProcess({options_.daemonPath, "--config", configFilePath(),
                "--runtime-root", runtimeRoot_, "--learning-directory",
                learningDirectory_, "--models-directory", modelsDirectory_});
  auto prepared = std::make_shared<beankey::Client>(socketPath(runtimeRoot_));
  const auto alive = alive_;
  preparationThread_ = std::jthread([this, prepared, alive](std::stop_token stop) {
    const auto deadline =
        std::chrono::steady_clock::now() + options_.startupTimeout;
    bool ready = false;
    while (!stop.stop_requested() &&
           std::chrono::steady_clock::now() < deadline) {
      if (prepared->tryConnect()) {
        ready = true;
        break;
      }
      std::this_thread::sleep_for(options_.startupPollInterval);
    }
    if (!stop.stop_requested() && alive->load()) {
      preparationDispatcher_.schedule([this, prepared, ready, alive] {
        if (!alive->load()) {
          return;
        }
        if (preparationThread_.joinable()) {
          preparationThread_.join();
        }
        preparing_ = false;
        if (ready) {
          client_ = prepared;
          ++connectionGeneration_;
          retryAfter_ = {};
        } else {
          retryAfter_ =
              std::chrono::steady_clock::now() + options_.startupRetryDelay;
        }
      });
    }
  });
  return false;
}

void BeanKeyEngine::invalidateConnection() {
  client_->disconnect();
  ++connectionGeneration_;
}

void BeanKeyEngine::setupModel(
    std::string target, const std::shared_ptr<std::atomic<bool>> &running) {
  if (running->exchange(true)) {
    FCITX_INFO() << "beankey setup " << target << ": already running";
    return;
  }
  const std::string cliPath = BEANKEY_CLI_PATH;
  // The thread never touches the engine, so a detached run cannot outlive it.
  std::thread([target = std::move(target), running, cliPath]() {
    FCITX_INFO() << "beankey setup " << target << ": started (" << cliPath
                 << ")";
    const int status = runSetupCommand(cliPath, target);
    if (status == 0) {
      FCITX_INFO() << "beankey setup " << target << ": completed";
    } else if (status < 0) {
      FCITX_WARN() << "beankey setup " << target
                   << ": could not start: " << std::strerror(-status);
    } else {
      FCITX_WARN() << "beankey setup " << target << ": exited with status "
                   << status;
    }
    running->store(false);
  }).detach();
}

std::chrono::milliseconds BeanKeyEngine::requestTimeout() const {
  return std::chrono::milliseconds(BEANKEY_REQUEST_TIMEOUT_MS);
}

} // namespace fcitx
