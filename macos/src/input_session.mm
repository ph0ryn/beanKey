#include "input_session.h"
#include "candidate_panel.h"
#include "key_event.h"
#include "text_input.h"
#include <string>

using namespace beankey;

@implementation BKInputSession {
  BKDaemonConnection *_connection;
  BKCandidatePanel *_panel;
  id<IMKTextInput> _textClient;
  std::string _sessionId;
  uint64_t _nextRequest;
  NSUInteger _generation;
  v2::StateResponse _state;
  macos::CandidateWindow _candidateWindow;
}
- (instancetype)initWithConnection:(BKDaemonConnection *)connection {
  return [self initWithConnection:connection
                   candidatePanel:[[BKCandidatePanel alloc] init]];
}
- (instancetype)initWithConnection:(BKDaemonConnection *)connection
                    candidatePanel:(BKCandidatePanel *)panel {
  self = [super init];
  if (self) {
    _connection = connection;
    _panel = panel;
    __weak BKInputSession *weakSelf = self;
    _panel.selectCandidate = ^(uint32_t index) {
      [weakSelf selectCandidate:index];
    };
    _panel.forgetCandidate = ^(uint32_t index) {
      [weakSelf forgetCandidate:index];
    };
    _panel.requestTypoCorrections = ^{
      [weakSelf requestTypos];
    };
  }
  return self;
}
- (void)activate {
  _candidateWindow = {};
  [_panel reset];
  [_connection prepare];
}
- (BOOL)learningAvailable {
  return _state.learning_available();
}
- (v2::Envelope)envelope {
  v2::Envelope request;
  request.set_protocol_version(Client::kProtocolVersion);
  request.set_request_id(_nextRequest++);
  request.set_session_id(_sessionId);
  return request;
}
- (void)clear {
  if (_textClient && !_state.preedit().empty()) {
    [_textClient setMarkedText:@""
                selectionRange:NSMakeRange(0, 0)
              replacementRange:NSMakeRange(NSNotFound, NSNotFound)];
  }
  _state.Clear();
  _sessionId.clear();
  _candidateWindow = {};
  [_panel reset];
}
- (void)fail {
  [_connection disconnect];
  [self clear];
}
// A session whose state could not be applied locally is dropped, but the
// shared transport stays alive: the daemon keeps its own session until it is
// ended, so end it without committing instead of leaving an orphaned
// composition behind.
- (void)abandon {
  if (!_sessionId.empty() && _generation == _connection.generation &&
      _connection.ready) {
    auto request = [self envelope];
    request.mutable_request()->mutable_end_session()->set_commit_composition(
        false);
    [_connection request:request];
  }
  [self clear];
}
- (BOOL)applyEnvelope:(const std::optional<v2::Envelope> &)envelope {
  if (!envelope ||
      envelope->body_case() != v2::Envelope::kResponse ||
      envelope->response().payload_case() != v2::Response::kStateResponse)
    return NO;
  const auto &state = envelope->response().state_response();
  if (!macos::applyText(state, _textClient, !_state.preedit().empty()))
    return NO;
  _state = state;
  _candidateWindow.update(_state);
  [_panel showState:_state window:_candidateWindow client:_textClient];
  return YES;
}
- (BOOL)start {
  if (_generation != _connection.generation)
    [self clear];
  if (!_sessionId.empty())
    return YES;
  if (!_connection.ready) {
    [_connection prepare];
    return NO;
  }
  _generation = _connection.generation;
  _sessionId = NSUUID.UUID.UUIDString.UTF8String;
  _nextRequest = 1;
  auto request = [self envelope];
  *request.mutable_request()
       ->mutable_start_session()
       ->mutable_surrounding_text() = macos::surroundingText(_textClient);
  const auto result = [_connection request:request];
  if (!result.envelope) {
    if (result.connectionAlive) {
      // A correlated protocol error only invalidates this session.
      [self clear];
    } else {
      [self fail];
    }
    return NO;
  }
  if (![self applyEnvelope:result.envelope]) {
    // A local presentation failure invalidates this session only; the shared
    // transport and other windows stay usable.
    [self abandon];
    return NO;
  }
  return YES;
}
- (BOOL)send:(const v2::Envelope &)request {
  const auto result = [_connection request:request];
  if (!result.envelope) {
    if (result.connectionAlive) {
      [self clear];
    } else {
      [self fail];
    }
    return NO;
  }
  if (![self applyEnvelope:result.envelope]) {
    [self abandon];
    return NO;
  }
  // A valid response may legitimately leave the key unconsumed (idle
  // passthrough or Ctrl+Backspace during composition) without discarding the
  // session.
  return _state.consumed();
}
- (BOOL)hasCandidateIndex:(uint32_t)index {
  for (const auto &candidate : _state.candidates())
    if (candidate.index() == index)
      return YES;
  return NO;
}
- (BOOL)selectCandidate:(uint32_t)index {
  // Only a candidate in the currently displayed state is selectable; a row
  // that outlived its list must not reach the daemon (matches Fcitx5's
  // candidateIndices_ guard).
  if (!_textClient || ![self start] || ![self hasCandidateIndex:index])
    return NO;
  auto request = [self envelope];
  request.mutable_request()->mutable_select_candidate()->set_index(index);
  return [self send:request];
}
- (void)forgetCandidate:(uint32_t)index {
  if (!_textClient || ![self start] || ![self hasCandidateIndex:index])
    return;
  auto request = [self envelope];
  request.mutable_request()->mutable_forget_candidate()->set_index(index);
  [self send:request];
}
- (void)requestTypos {
  if (!_textClient || ![self start])
    return;
  auto request = [self envelope];
  request.mutable_request()->mutable_request_typo_corrections();
  [self send:request];
}
- (void)refreshLearningAvailability {
  // `start` performs no text-client queries when none is attached, so the menu
  // can learn the daemon learning flags without the activation-time queries
  // that break Chromium.
  static_cast<void>([self start]);
}
- (void)resetLearning {
  // The menu command must work before the first key has attached a text
  // client; starting the session is enough to send it.
  if (![self start])
    return;
  auto request = [self envelope];
  request.mutable_request()->mutable_reset_learning();
  [self send:request];
}
- (BOOL)handleEvent:(NSEvent *)event client:(id<IMKTextInput>)client {
  if (event.type != NSEventTypeKeyDown)
    return NO;
  _textClient = client;
  auto key = macos::keyEvent(event);
  if (key.action() == v2::USER_ACTION_UNSPECIFIED) {
    if (event.modifierFlags & NSEventModifierFlagCommand)
      [self commit:client];
    return NO;
  }
  if (![self start]) {
    [self clear];
    return NO;
  }
  const auto forbidden = NSEventModifierFlagCommand |
                         NSEventModifierFlagControl | NSEventModifierFlagOption |
                         NSEventModifierFlagShift;
  NSString *text = event.characters;
  if (!(event.modifierFlags & forbidden) && text.length == 1 &&
      [text characterAtIndex:0] >= '1' && [text characterAtIndex:0] <= '9') {
    const auto index = _candidateWindow.candidateForDigit(
        _state, [text characterAtIndex:0] - '1');
    if (index)
      return [self selectCandidate:*index];
  }
  *key.mutable_surrounding_text() = macos::surroundingText(client);
  auto request = [self envelope];
  *request.mutable_request()->mutable_key_event() = key;
  return [self send:request];
}
- (void)commit:(id<IMKTextInput>)client {
  _textClient = client;
  if (_sessionId.empty() || _generation != _connection.generation) {
    [self clear];
    return;
  }
  auto request = [self envelope];
  request.mutable_request()->mutable_commit_composition();
  [self send:request];
}
- (void)deactivate:(id<IMKTextInput>)client {
  _textClient = client;
  if (_generation != _connection.generation) {
    // A stale session was invalidated by an earlier transport failure.
    [self clear];
    _textClient = nil;
    return;
  }
  if (!_sessionId.empty() && _connection.ready) {
    // Commit and end in a single bounded request instead of a 5s commit
    // followed by another 5s teardown.
    auto request = [self envelope];
    request.mutable_request()->mutable_end_session()->set_commit_composition(
        true);
    const auto result = [_connection request:request];
    if (result.envelope) {
      // Apply the final commit so the marked text is inserted exactly once.
      static_cast<void>([self applyEnvelope:result.envelope]);
    } else if (!result.connectionAlive) {
      [self fail];
    }
  }
  [self clear];
  _textClient = nil;
}
@end
