#pragma once

#include <fcitx-utils/eventdispatcher.h>
#include <fcitx/action.h>
#include <fcitx/inputcontextproperty.h>
#include <fcitx/inputmethodengine.h>

#include <atomic>
#include <chrono>
#include <cstdint>
#include <memory>
#include <string>
#include <thread>
#include <unordered_set>

#include "beankey.pb.h"
#include "client.h"

namespace fcitx {

class Instance;
class InputContext;
class KeyEvent;

class BeanKeyEngine;

struct BeanKeyEngineOptions {
  BeanKeyEngineOptions();

  std::string daemonPath;
  std::chrono::milliseconds startupTimeout;
  std::chrono::milliseconds startupPollInterval;
  std::chrono::milliseconds startupRetryDelay;
};

class BeanKeyState final : public InputContextProperty {
public:
  BeanKeyState(InputContext *inputContext, BeanKeyEngine *engine);
  ~BeanKeyState() override;

  bool focusIn();
  void focusOut(bool commitComposition = false);
  bool processKey(KeyEvent &event);
  bool selectCandidate(std::uint32_t index);
  bool forgetCandidate(std::uint32_t index);
  bool resetLearning();
  bool requestTypoCorrections();
  bool learningAvailable() const;
  bool learningWritable() const;
  void reset();

private:
  bool start();
  bool send(beankey::v2::Envelope request);
  bool apply(const beankey::v2::StateResponse &state);
  bool handleFailure(const beankey::ClientResponse &response);
  const beankey::v2::StateResponse *
  stateOf(const beankey::ClientResponse &response) const;
  void fillSurroundingText(beankey::v2::SurroundingText *surrounding) const;
  void clearUi();
  void invalidateStaleSession();
  void discardSession();
  void failConnection();
  beankey::v2::Envelope envelope();

  InputContext *inputContext_;
  BeanKeyEngine *engine_;
  std::string sessionId_;
  std::uint64_t nextRequestId_ = 1;
  std::uint64_t connectionGeneration_ = 0;
  bool started_ = false;
  std::int32_t selectedCandidate_ = -1;
  std::int32_t candidateWindowStart_ = 0;
  bool lmTypoAvailable_ = false;
  bool learningAvailable_ = false;
  bool learningWritable_ = false;
  std::unordered_set<std::uint32_t> candidateIndices_;
};

class BeanKeyEngine final : public InputMethodEngineV2 {
public:
  explicit BeanKeyEngine(Instance *instance, BeanKeyEngineOptions options = {});
  ~BeanKeyEngine() override;

  void activate(const InputMethodEntry &entry,
                InputContextEvent &event) override;
  void deactivate(const InputMethodEntry &entry,
                  InputContextEvent &event) override;
  void keyEvent(const InputMethodEntry &entry, KeyEvent &event) override;
  void reset(const InputMethodEntry &entry, InputContextEvent &event) override;

  BeanKeyState *state(InputContext *inputContext);
  beankey::Client &client();
  bool ensureConnected();
  std::chrono::milliseconds requestTimeout() const;

private:
  friend class BeanKeyState;
  void syncLearningAction(InputContext *inputContext);
  void syncSetupActions(InputContext *inputContext);
  void setupModel(std::string target,
                  const std::shared_ptr<std::atomic<bool>> &running);
  void invalidateConnection();

  Instance *instance_;
  BeanKeyEngineOptions options_;
  std::string runtimeRoot_;
  std::string learningDirectory_;
  std::string modelsDirectory_;
  std::shared_ptr<beankey::Client> client_;
  std::uint64_t connectionGeneration_ = 0;
  EventDispatcher preparationDispatcher_;
  std::jthread preparationThread_;
  // Shared with the preparation thread and its posted callback so neither can
  // touch a destroyed engine.
  std::shared_ptr<std::atomic<bool>> alive_ =
      std::make_shared<std::atomic<bool>>(true);
  bool preparing_ = false;
  std::chrono::steady_clock::time_point retryAfter_{};
  FactoryFor<BeanKeyState> factory_;
  SimpleAction resetLearningAction_;
  SimpleAction setupZenzaiAction_;
  SimpleAction setupLmTypoAction_;
  // Shared with the background setup thread, which never touches the engine.
  std::shared_ptr<std::atomic<bool>> zenzaiSetupRunning_ =
      std::make_shared<std::atomic<bool>>(false);
  std::shared_ptr<std::atomic<bool>> lmTypoSetupRunning_ =
      std::make_shared<std::atomic<bool>>(false);
};

} // namespace fcitx
