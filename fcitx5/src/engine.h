#pragma once

#include <fcitx-utils/eventdispatcher.h>
#include <fcitx/action.h>
#include <fcitx/inputcontextproperty.h>
#include <fcitx/inputmethodengine.h>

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
  bool selectTypoCorrection(std::uint32_t index);
  bool forgetCandidate(std::uint32_t index);
  bool resetLearning();
  bool requestTypoCorrections();
  bool learningAvailable() const;
  bool learningWritable() const;
  void reset();

private:
  bool start();
  bool commitComposition();
  bool send(beankey::v1::Envelope request);
  bool apply(const beankey::v1::StateResponse &state);
  void showTypoCorrections(const beankey::v1::TypoCorrectionResponse &response);
  void displayTypoCorrections();
  void fillSurroundingText(beankey::v1::SurroundingText *surrounding) const;
  void clearUi();
  void invalidateStaleSession();
  void failSession();
  beankey::v1::Envelope envelope();

  InputContext *inputContext_;
  BeanKeyEngine *engine_;
  std::string sessionId_;
  std::uint64_t nextRequestId_ = 1;
  std::uint64_t connectionGeneration_ = 0;
  bool started_ = false;
  std::int32_t selectedCandidate_ = -1;
  std::int32_t candidateWindowStart_ = 0;
  beankey::v1::StateResponse normalState_;
  beankey::v1::TypoCorrectionResponse typoCandidates_;
  int typoSelection_ = 0;
  int typoWindowStart_ = 0;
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

  Instance *instance_;
  BeanKeyEngineOptions options_;
  std::string runtimeRoot_;
  std::string learningDirectory_;
  std::shared_ptr<beankey::Client> client_;
  std::uint64_t connectionGeneration_ = 0;
  EventDispatcher preparationDispatcher_;
  std::jthread preparationThread_;
  bool preparing_ = false;
  std::chrono::steady_clock::time_point retryAfter_{};
  FactoryFor<BeanKeyState> factory_;
  SimpleAction resetLearningAction_;
};

} // namespace fcitx
