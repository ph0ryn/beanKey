#include "candidate_panel.h"
#include "input_session.h"
#include "text_input.h"
#import <Carbon/Carbon.h>
#include <algorithm>
#include <array>
#include <chrono>
#include <cstdlib>
#include <cstring>
#include <iostream>
#include <map>
#include <sys/socket.h>
#include <sys/un.h>
#include <thread>
#include <unistd.h>
#include <vector>

using beankey::v2::Envelope;
using beankey::v2::Request;

static void require(bool value, const char *message) {
  if (!value) {
    std::cerr << message << '\n';
    std::exit(1);
  }
}

// Exercise Cocoa's actual marked-text implementation behind the IMK client API.
@interface BKTestTextView : NSTextView
@end
@implementation BKTestTextView
- (void)setMarkedText:(id)text
       selectionRange:(NSRange)selection
     replacementRange:(NSRange)replacement {
  [self setMarkedText:text
         selectedRange:selection
      replacementRange:replacement];
}
- (NSArray *)validAttributesForMarkedText {
  return @[ NSUnderlineStyleAttributeName ];
}
- (NSString *)stringFromRange:(NSRange)range
                  actualRange:(NSRangePointer)actual {
  if (range.location > self.string.length)
    return nil;
  *actual = NSIntersectionRange(range, NSMakeRange(0, self.string.length));
  return [self.string substringWithRange:*actual];
}
- (NSDictionary *)attributesForCharacterIndex:(NSUInteger)index
                          lineHeightRectangle:(NSRect *)rect {
  (void)index;
  *rect = NSMakeRect(100, 300, 1, 20);
  return @{};
}
- (NSInteger)windowLevel {
  return NSNormalWindowLevel;
}
- (NSString *)bundleIdentifier {
  return @"beanKey.tests";
}
@end

static NSEvent *key(unsigned short code, NSString *text,
                    NSEventModifierFlags modifiers = 0,
                    NSString *logical = nil) {
  return [NSEvent keyEventWithType:NSEventTypeKeyDown
                          location:NSZeroPoint
                     modifierFlags:modifiers
                         timestamp:0
                      windowNumber:0
                           context:nil
                        characters:text
       charactersIgnoringModifiers:logical ? logical : text
                         isARepeat:NO
                           keyCode:code];
}
static NSEvent *rightMouseDownEvent() {
  return [NSEvent mouseEventWithType:NSEventTypeRightMouseDown
                            location:NSZeroPoint
                       modifierFlags:0
                           timestamp:0
                        windowNumber:0
                             context:nil
                         eventNumber:0
                          clickCount:1
                            pressure:1.0];
}
static NSArray<NSEvent *> *optionEvents() {
  return @[
    key(kVK_ANSI_A, @"å", NSEventModifierFlagOption, @"a"),
    key(kVK_ANSI_A, @"Å", NSEventModifierFlagOption | NSEventModifierFlagShift,
        @"A"),
    key(kVK_ANSI_Minus, @"¯", NSEventModifierFlagOption, @"-"),
    key(kVK_ANSI_Period, @"˘",
        NSEventModifierFlagOption | NSEventModifierFlagShift, @">")
  ];
}
static void waitReady(BKDaemonConnection *connection) {
  [connection prepare];
  NSDate *deadline = [NSDate dateWithTimeIntervalSinceNow:10];
  while (!connection.ready && deadline.timeIntervalSinceNow > 0)
    [[NSRunLoop currentRunLoop]
        runUntilDate:[NSDate dateWithTimeIntervalSinceNow:0.01]];
  require(connection.ready, "The socket must become ready asynchronously");
}
static bool transfer(int socket, void *buffer, size_t size, bool writing) {
  auto *bytes = static_cast<char *>(buffer);
  while (size) {
    const ssize_t count =
        writing ? write(socket, bytes, size) : read(socket, bytes, size);
    if (count <= 0)
      return false;
    bytes += count;
    size -= static_cast<size_t>(count);
  }
  return true;
}
static bool readFrame(int socket, Envelope &envelope) {
  uint32_t size = 0;
  for (unsigned shift = 0; shift <= 28; shift += 7) {
    uint8_t byte;
    if (!transfer(socket, &byte, 1, false))
      return false;
    size |= (byte & 0x7fU) << shift;
    if (!(byte & 0x80U)) {
      require(size < 1024 * 1024, "bounded test request");
      std::string payload(size, '\0');
      return transfer(socket, payload.data(), size, false) &&
             envelope.ParseFromString(payload);
    }
  }
  return false;
}
static void writeFrame(int socket, const Envelope &envelope) {
  std::string payload = envelope.SerializeAsString();
  uint32_t size = payload.size();
  do {
    uint8_t byte = size & 0x7f;
    size >>= 7;
    if (size)
      byte |= 0x80;
    require(transfer(socket, &byte, 1, true), "write prefix");
  } while (size);
  require(transfer(socket, payload.data(), payload.size(), true),
          "write frame");
}

static Envelope responseFor(const Envelope &request) {
  Envelope response;
  response.set_protocol_version(beankey::Client::kProtocolVersion);
  response.set_request_id(request.request_id());
  response.set_session_id(request.session_id());
  return response;
}

static void addCandidate(beankey::v2::StateResponse *state,
                         const std::string &text, uint32_t index) {
  auto *candidate = state->add_candidates();
  candidate->set_text(text);
  candidate->set_index(index);
  candidate->set_is_regular(true);
}

struct FakeSession {
  std::string preedit;
  bool typo = false;
  int typoSelection = 0;
  std::vector<std::pair<std::string, std::string>> typos;
  beankey::v2::StateResponse normal;
};

static void renderNormal(FakeSession &session,
                         beankey::v2::StateResponse *state) {
  state->set_consumed(true);
  state->set_lm_typo_available(true);
  state->set_learning_available(true);
  state->set_learning_writable(true);
  state->set_candidate_window(beankey::v2::CANDIDATE_WINDOW_HIDDEN);
  state->set_selected_candidate(-1);
  state->set_input_state(beankey::v2::INPUT_STATE_NONE);
  if (!session.preedit.empty()) {
    state->set_preedit(session.preedit);
    if (session.preedit == "くだし") {
      state->set_input_state(beankey::v2::INPUT_STATE_COMPOSING);
      state->set_preedit_cursor(3);
      state->mutable_prediction()->set_display_text("下さい");
    } else if (session.preedit == "ください") {
      state->set_input_state(beankey::v2::INPUT_STATE_COMPOSING);
      state->set_preedit_cursor(4);
    } else {
      state->set_input_state(beankey::v2::INPUT_STATE_SELECTING);
      state->set_candidate_window(beankey::v2::CANDIDATE_WINDOW_SELECTING);
      state->set_selected_candidate(0);
      state->set_preedit_cursor(session.preedit == "「」" ? 2 : 3);
      state->set_highlighted_preedit_length(2);
      addCandidate(state, session.preedit, 0);
    }
  }
  session.normal = *state;
}

// A scripted daemon that owns typo mode, selection and lifecycle.
static bool serve(int connection,
                  std::vector<Envelope> &requests, int &typoRequests,
                  bool &sawCorrelatedError) {
  std::map<std::string, FakeSession> sessions;
  std::map<std::string, uint64_t> requestIds;
  Envelope request;
  while (readFrame(connection, request)) {
    requests.push_back(request);
    if (request.body_case() != Envelope::kRequest)
      return false;
    const auto &body = request.request();
    auto &last = requestIds[request.session_id()];
    if (request.request_id() != last + 1)
      return false;
    last = request.request_id();
    auto response = responseFor(request);
    auto *responseBody = response.mutable_response();
    auto &session = sessions[request.session_id()];
    auto *state = responseBody->mutable_state_response();
    switch (body.payload_case()) {
    case Request::kStartSession:
      session = FakeSession{};
      state->set_reset(true);
      state->set_consumed(true);
      state->set_lm_typo_available(true);
      state->set_learning_available(true);
      state->set_learning_writable(true);
      state->set_input_state(beankey::v2::INPUT_STATE_NONE);
      state->set_candidate_window(beankey::v2::CANDIDATE_WINDOW_HIDDEN);
      session.normal = *state;
      break;
    case Request::kRequestTypoCorrections: {
      ++typoRequests;
      if (typoRequests == 7) {
        session.typo = false;
        state->CopyFrom(session.normal);
        break;
      }
      session.typo = true;
      session.typoSelection = 0;
      session.typos.clear();
      const int count = typoRequests == 2 ? 10 : 12;
      for (int index = 0; index < count; ++index)
        session.typos.emplace_back("候補" + std::to_string(index),
                                   "訂正" + std::to_string(index));
      state->CopyFrom(session.normal);
      state->clear_candidates();
      for (std::size_t index = 0; index < session.typos.size(); ++index) {
        auto *candidate = state->add_candidates();
        candidate->set_text(session.typos[index].first);
        candidate->set_annotation(session.typos[index].second);
        candidate->set_index(static_cast<uint32_t>(index));
        candidate->set_is_regular(false);
      }
      state->set_consumed(true);
      state->set_selected_candidate(0);
      state->set_candidate_window(
          beankey::v2::CANDIDATE_WINDOW_TYPO_CORRECTION);
      state->set_input_state(beankey::v2::INPUT_STATE_TYPO_CORRECTION);
      break;
    }
    case Request::kSelectCandidate: {
      const auto index = body.select_candidate().index();
      if (session.typo) {
        if (index >= session.typos.size()) {
          responseBody->mutable_protocol_error()->set_code(
              beankey::v2::ProtocolError::CODE_INVALID_PAYLOAD);
          break;
        }
        state->set_consumed(true);
        state->set_commit(session.typos[index].first);
      } else {
        state->set_consumed(true);
        state->set_commit(session.preedit);
      }
      state->set_reset(true);
      state->set_input_state(beankey::v2::INPUT_STATE_NONE);
      state->set_candidate_window(beankey::v2::CANDIDATE_WINDOW_HIDDEN);
      session = FakeSession{};
      break;
    }
    case Request::kForgetCandidate: {
      state->set_consumed(true);
      state->set_preedit(session.preedit);
      state->set_preedit_cursor(
          static_cast<uint32_t>(session.preedit.size()));
      state->set_input_state(beankey::v2::INPUT_STATE_SELECTING);
      state->set_candidate_window(beankey::v2::CANDIDATE_WINDOW_SELECTING);
      state->set_selected_candidate(0);
      addCandidate(state, session.preedit, 0);
      session.normal = *state;
      break;
    }
    case Request::kResetLearning:
      state->set_consumed(true);
      session.normal = *state;
      break;
    case Request::kResetSession:
      session = FakeSession{};
      state->set_reset(true);
      state->set_consumed(true);
      state->set_input_state(beankey::v2::INPUT_STATE_NONE);
      state->set_candidate_window(beankey::v2::CANDIDATE_WINDOW_HIDDEN);
      session.normal = *state;
      break;
    case Request::kEndSession: {
      const auto commit = body.end_session().commit_composition()
                              ? session.preedit
                              : std::string{};
      state->set_consumed(true);
      state->set_commit(commit);
      state->set_reset(true);
      state->set_input_state(beankey::v2::INPUT_STATE_NONE);
      state->set_candidate_window(beankey::v2::CANDIDATE_WINDOW_HIDDEN);
      session = FakeSession{};
      break;
    }
    case Request::kKeyEvent: {
      const auto &event = body.key_event();
      const auto action = event.action();
      if (session.typo &&
          (action == beankey::v2::USER_ACTION_DOWN ||
           action == beankey::v2::USER_ACTION_UP ||
           action == beankey::v2::USER_ACTION_SPACE)) {
        const bool forward =
            action == beankey::v2::USER_ACTION_DOWN ||
            (action == beankey::v2::USER_ACTION_SPACE && !event.shift());
        session.typoSelection =
            std::clamp(session.typoSelection + (forward ? 1 : -1), 0,
                       static_cast<int>(session.typos.size()) - 1);
        state->CopyFrom(session.normal);
        state->clear_candidates();
        for (std::size_t index = 0; index < session.typos.size(); ++index) {
          auto *candidate = state->add_candidates();
          candidate->set_text(session.typos[index].first);
          candidate->set_annotation(session.typos[index].second);
          candidate->set_index(static_cast<uint32_t>(index));
          candidate->set_is_regular(false);
        }
        state->set_consumed(true);
        state->set_selected_candidate(session.typoSelection);
        state->set_candidate_window(
            beankey::v2::CANDIDATE_WINDOW_TYPO_CORRECTION);
        state->set_input_state(beankey::v2::INPUT_STATE_TYPO_CORRECTION);
        break;
      }
      if (session.typo && action == beankey::v2::USER_ACTION_ENTER) {
        state->set_consumed(true);
        state->set_commit(session.typos[session.typoSelection].first);
        state->set_reset(true);
        state->set_input_state(beankey::v2::INPUT_STATE_NONE);
        state->set_candidate_window(beankey::v2::CANDIDATE_WINDOW_HIDDEN);
        session = FakeSession{};
        break;
      }
      if (session.typo && action == beankey::v2::USER_ACTION_ESCAPE) {
        session.typo = false;
        state->CopyFrom(session.normal);
        break;
      }
      if (session.typo)
        session.typo = false;

      if (action == beankey::v2::USER_ACTION_INPUT && event.input() == "x") {
        response.set_request_id(request.request_id() + 1);
        break;
      }
      if (action == beankey::v2::USER_ACTION_INPUT && event.input() == "e") {
        sawCorrelatedError = true;
        responseBody->mutable_protocol_error()->set_code(
            beankey::v2::ProtocolError::CODE_INVALID_PAYLOAD);
        break;
      }
      if (action == beankey::v2::USER_ACTION_INPUT && event.option()) {
        state->set_consumed(true);
        state->set_commit(event.input());
        state->set_reset(true);
        state->set_input_state(beankey::v2::INPUT_STATE_NONE);
        state->set_candidate_window(beankey::v2::CANDIDATE_WINDOW_HIDDEN);
        session = FakeSession{};
        break;
      }
      if (action == beankey::v2::USER_ACTION_INPUT) {
        session.preedit =
            event.input() == "b" ? "「」"
                                 : event.input() == "p" ? "くだし" : "仮名😀";
        if (event.input() == "p") {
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
        renderNormal(session, state);
        break;
      }
      if (action == beankey::v2::USER_ACTION_TAB) {
        require(session.preedit == "くだし",
                "Tab reaches the active prediction session");
        session.preedit = "ください";
        renderNormal(session, state);
        break;
      }
      if (action == beankey::v2::USER_ACTION_ESCAPE) {
        session.preedit.clear();
        renderNormal(session, state);
        break;
      }
      if (action == beankey::v2::USER_ACTION_ENTER ||
          action == beankey::v2::USER_ACTION_DOWN) {
        require(!session.preedit.empty(),
                "commit and navigation need an active composition");
        if (action == beankey::v2::USER_ACTION_ENTER) {
          state->set_consumed(true);
          state->set_commit(session.preedit);
          state->set_reset(true);
          state->set_input_state(beankey::v2::INPUT_STATE_NONE);
          state->set_candidate_window(beankey::v2::CANDIDATE_WINDOW_HIDDEN);
          session = FakeSession{};
          break;
        }
        renderNormal(session, state);
        break;
      }
      renderNormal(session, state);
      break;
    }
    default:
      return false;
    }
    writeFrame(connection, response);
  }
  close(connection);
  return true;
}

static void fakeDaemonTest() {
  using namespace beankey;
  std::array<char, 64> pattern{};
  std::strcpy(pattern.data(), "/private/tmp/beankey-macos-test.XXXXXX");
  require(mkdtemp(pattern.data()) != nullptr, "temporary socket directory");
  std::string path = std::string(pattern.data()) + "/test.sock";
  const int listener = socket(AF_UNIX, SOCK_STREAM, 0);
  sockaddr_un address{};
  address.sun_family = AF_UNIX;
  std::strcpy(address.sun_path, path.c_str());
  require(bind(listener, reinterpret_cast<sockaddr *>(&address),
               sizeof(address)) == 0 &&
              listen(listener, 1) == 0,
          "listen");
  std::vector<v2::Envelope> requests;
  int typoRequests = 0;
  bool sawCorrelatedError = false;
  std::thread server([listener, &requests, &typoRequests,
                      &sawCorrelatedError] {
    const int connection = accept(listener, nullptr, nullptr);
    require(connection >= 0, "accept");
    require(serve(connection, requests, typoRequests, sawCorrelatedError),
            "fake daemon script");
    close(listener);
  });
  BKDaemonConnection *connection =
      [[BKDaemonConnection alloc] initWithSocketPath:macos::string(path)
                                            launcher:^BOOL {
                                              return YES;
                                            }];
  waitReady(connection);
  BKInputSession *session =
      [[BKInputSession alloc] initWithConnection:connection];
  BKTestTextView *view =
      [[BKTestTextView alloc] initWithFrame:NSMakeRect(0, 0, 500, 300)];
  id<IMKTextInput> client = (id<IMKTextInput>)view;
  view.string = @"前😀選択後";
  view.selectedRange = NSMakeRange(3, 2);
  const auto surrounding = macos::surroundingText(client);
  require(surrounding.available() && surrounding.text() == "前😀選択後" &&
              surrounding.anchor() == 2 && surrounding.cursor() == 4,
          "selected surrounding text uses scalar offsets");
  view.string = @"";
  view.selectedRange = NSMakeRange(0, 0);
  [session activate];
  require([session handleEvent:key(kVK_ANSI_A, @"a") client:client],
          "consume input");
  require([view.string isEqualToString:@"仮名😀"] && view.hasMarkedText &&
              view.selectedRange.location == 4,
          "Cocoa marked text and emoji cursor");
  require([session handleEvent:key(kVK_ANSI_1, @"1") client:client],
          "number candidate selection");
  require([view.string isEqualToString:@"仮名😀"] && !view.hasMarkedText,
          "candidate commit without duplicate text");
  require([session handleEvent:key(kVK_ANSI_A, @"a") client:client],
          "composition for mouse selection");
  BKCandidatePanel *panel = nil;
  for (NSWindow *window in NSApp.windows)
    if ([window isKindOfClass:BKCandidatePanel.class] && window.visible)
      panel = (BKCandidatePanel *)window;
  require(panel && !panel.canBecomeKeyWindow && !panel.canBecomeMainWindow,
          "candidate panel must not steal keyboard focus");
  NSButton *row = (NSButton *)panel.contentView.subviews.firstObject;
  require([row isKindOfClass:NSButton.class],
          "candidate exposes a selection button");
  NSView *label = row.subviews[1];
  const NSPoint labelPoint =
      [row convertPoint:NSMakePoint(NSMidX(label.frame), NSMidY(label.frame))
                 toView:panel.contentView];
  require([panel.contentView hitTest:labelPoint] == row,
          "candidate text must forward clicks to its row");
  [row performClick:nil];
  require([view.string isEqualToString:@"仮名😀仮名😀"] && !view.hasMarkedText,
          "mouse selection commits without duplicate text");

  const auto compose = [&] {
    require([session handleEvent:key(kVK_ANSI_A, @"a") client:client],
            "compose before requesting typo corrections");
  };
  const auto requestTypos = [&] {
    panel.requestTypoCorrections();
    require(panel.contentView.subviews.count == 9,
            "typo response did not fill the candidate window");
  };
  const auto down = [&](int count) {
    for (int i = 0; i < count; ++i)
      require([session handleEvent:key(kVK_DownArrow, @"") client:client],
              "typo navigation is consumed by the daemon");
  };

  compose();
  requestTypos(); // twelve candidates
  {
    NSButton *first = (NSButton *)panel.contentView.subviews.firstObject;
    require([((NSTextField *)first.subviews[1]).stringValue
                    isEqualToString:@"候補0"] &&
                [((NSTextField *)first.subviews[2]).stringValue
                    isEqualToString:@"訂正0"],
            "typo rows show converted text and its reading");
  }
  require(![session handleEvent:key(kVK_PageDown, @"") client:client] &&
              [panel displayedCandidateAtRow:0] == 0,
          "PageDown remains passthrough, not a new paging binding");
  down(9);
  require([panel displayedCandidateAtRow:8] == 9,
          "tenth correction is visible beyond the initial window");
  require([session handleEvent:key(kVK_Space, @" ") client:client] &&
              [panel displayedCandidateAtRow:8] == 10,
          "Space advances the daemon-owned selection");
  down(2);
  require([panel displayedCandidateAtRow:8] == 11,
          "forward navigation clamps at the last correction");
  require([session handleEvent:key(kVK_UpArrow, @"") client:client],
          "Up moves the daemon-owned selection backward");
  require([session handleEvent:key(kVK_ANSI_9, @"9") client:client] &&
              [view.string hasSuffix:@"候補11"],
          "Up then digit commits the clamped-then-previous correction");

  compose();
  requestTypos(); // ten candidates
  down(9);
  row = (NSButton *)panel.contentView.subviews.lastObject;
  [row performClick:nil];
  require([view.string hasSuffix:@"候補9"] && ![panel displayedCandidateAtRow:0],
          "clicking a shifted window sends absolute correction index nine");

  compose();
  requestTypos(); // twelve candidates
  down(2);
  require([session handleEvent:key(kVK_Space, @" ", NSEventModifierFlagShift)
                        client:client] &&
              [session handleEvent:key(kVK_ANSI_N, @"n",
                                       NSEventModifierFlagControl) client:client] &&
              [session handleEvent:key(kVK_ANSI_P, @"p",
                                       NSEventModifierFlagControl) client:client],
          "ShiftSpace, CtrlN and CtrlP navigate the daemon selection");
  require([session handleEvent:key(kVK_Return, @"\r") client:client] &&
              [view.string hasSuffix:@"候補1"],
          "Enter commits the daemon-highlighted correction");

  compose();
  requestTypos();
  down(9);
  require([session handleEvent:key(kVK_Escape, @"\033") client:client] &&
              [panel displayedCandidateAtRow:0] == 0,
          "Escape restores the normal candidate window");

  compose();
  requestTypos();
  down(9);
  require([session handleEvent:key(kVK_ANSI_B, @"b") client:client] &&
              [panel displayedCandidateAtRow:0] == 0,
          "ordinary input restores a normal, unshifted candidate window");
  require([session handleEvent:key(kVK_ANSI_1, @"1") client:client],
          "normal digit selection after ordinary input");

  compose();
  requestTypos();
  down(9);
  panel.requestTypoCorrections(); // empty refresh
  require([panel displayedCandidateAtRow:0] == 0,
          "empty response discards stale corrections and restores normal rows");
  require([session handleEvent:key(kVK_ANSI_1, @"1") client:client],
          "normal digit selection after an empty typo response");

  compose();
  requestTypos();
  down(9);
  [session activate];
  require(![panel displayedCandidateAtRow:0] && !panel.visible,
          "activation reset discards the visible typo window");
  down(1); // the daemon still owns the mode and applies this Down once
  require([session handleEvent:key(kVK_Escape, @"\033") client:client],
          "clear composition before the bracket regression scenarios");

  for (int selection = 0; selection < 2; ++selection) {
    view.string = @"前😀後";
    view.selectedRange = NSMakeRange(3, 0);
    require([session handleEvent:key(kVK_ANSI_B, @"b") client:client],
            "bracket composition");
    require([session handleEvent:(selection == 0 ? key(kVK_Return, @"\r")
                                                : key(kVK_ANSI_1, @"1"))
                            client:client],
            "bracket selection");
    require([view.string isEqualToString:@"前😀「」後"] &&
                !view.hasMarkedText &&
                NSEqualRanges(view.selectedRange, NSMakeRange(5, 0)),
            "bracket commit leaves the caret after the inserted text");
  }
  view.string = @"";
  view.selectedRange = NSMakeRange(0, 0);
  for (NSEvent *event in optionEvents())
    require([session handleEvent:event client:client],
            "Option events reach daemon transport");
  require(
      [view.string isEqualToString:@"åÅ¯˘"] && !view.hasMarkedText,
      "generated Option text survives native event, IPC and client insertion");
  view.string = @"";
  view.selectedRange = NSMakeRange(0, 0);
  require([session handleEvent:key(kVK_ANSI_P, @"p") client:client] &&
              [view.string isEqualToString:@"くだし"] && view.hasMarkedText,
          "correction prediction preserves the current marked reading");
  NSTextField *predictionLabel =
      (NSTextField *)panel.contentView.subviews.lastObject;
  require(panel.visible && !panel.canBecomeKeyWindow &&
              [predictionLabel isKindOfClass:NSTextField.class] &&
              [predictionLabel.stringValue isEqualToString:@"→ 下さい"],
          "prediction-only panel shows the daemon correction without focus");
  require([session handleEvent:key(kVK_Tab, @"\t") client:client] &&
              [view.string isEqualToString:@"ください"] && view.hasMarkedText &&
              !panel.visible,
          "native Tab applies corrected marked text without committing it");
  require([session handleEvent:key(kVK_Return, @"\r") client:client] &&
              [view.string isEqualToString:@"ください"] && !view.hasMarkedText,
          "Enter commits accepted prediction exactly once");
  view.string = @"仮名😀仮名😀";
  view.selectedRange = NSMakeRange(view.string.length, 0);
  require([session handleEvent:key(kVK_ANSI_A, @"a") client:client],
          "new composition");
  requestTypos();
  down(9);
  require(![session handleEvent:key(kVK_ANSI_X, @"x") client:client],
          "mismatched request must return the key");
  require([view.string isEqualToString:@"仮名😀仮名😀"] && !view.hasMarkedText,
          "failure only clears the active marked text");
  require(!connection.ready, "mismatched response disconnects transport");
  require(![panel displayedCandidateAtRow:0] && !panel.visible,
          "transport failure discards the candidate rows");
  [session deactivate:client];
  server.join();

  std::vector<uint32_t> selectedCandidates;
  int forwardedDown = 0;
  int forwardedUpOrSpace = 0;
  int forwardedEnter = 0;
  int forwardedEscape = 0;
  int forwardedTab = 0;
  std::vector<std::string> optionInputs;
  for (const auto &request : requests) {
    if (request.body_case() != v2::Envelope::kRequest)
      continue;
    const auto &body = request.request();
    if (body.payload_case() == v2::Request::kSelectCandidate)
      selectedCandidates.push_back(body.select_candidate().index());
    if (body.payload_case() != v2::Request::kKeyEvent)
      continue;
    const auto &event = body.key_event();
    if (event.option())
      optionInputs.push_back(event.input());
    forwardedTab += event.action() == v2::USER_ACTION_TAB;
    forwardedDown += event.action() == v2::USER_ACTION_DOWN;
    forwardedUpOrSpace += event.action() == v2::USER_ACTION_UP ||
                          event.action() == v2::USER_ACTION_SPACE;
    forwardedEnter += event.action() == v2::USER_ACTION_ENTER;
    forwardedEscape += event.action() == v2::USER_ACTION_ESCAPE;
  }
  require(optionInputs ==
              std::vector<std::string>({"å", "Å", "¯", "˘"}),
          "wire carries the native generated Option text");
  require(selectedCandidates ==
              std::vector<uint32_t>({0, 0, 11, 9, 0, 0, 0}),
          "digit and click send absolute correction indices");
  require(forwardedTab == 1,
          "native prediction Tab is forwarded exactly once as a semantic key");
  require(forwardedDown >= 10 && forwardedUpOrSpace >= 4 &&
              forwardedEnter >= 3 && forwardedEscape >= 2,
          "typo navigation is forwarded as semantic keys");
  require(sawCorrelatedError == false,
          "the fake daemon must not inject a correlated error here");
  unlink(path.c_str());
  rmdir(pattern.data());
}

static void sharedConnectionRecoveryTest() {
  using namespace beankey;
  std::array<char, 64> pattern{};
  std::strcpy(pattern.data(), "/private/tmp/beankey-macos-recovery.XXXXXX");
  require(mkdtemp(pattern.data()) != nullptr, "recovery socket directory");
  const std::string path = std::string(pattern.data()) + "/test.sock";
  const int listener = socket(AF_UNIX, SOCK_STREAM, 0);
  sockaddr_un address{};
  address.sun_family = AF_UNIX;
  std::strcpy(address.sun_path, path.c_str());
  require(listener >= 0 &&
              bind(listener, reinterpret_cast<sockaddr *>(&address),
                   sizeof(address)) == 0 &&
              listen(listener, 1) == 0,
          "recovery listener");
  std::array<std::vector<v2::Envelope>, 2> requests;
  std::thread server([listener, &requests] {
    for (auto &received : requests) {
      const int socket = accept(listener, nullptr, nullptr);
      const timeval timeout{5, 0};
      require(socket >= 0 && setsockopt(socket, SOL_SOCKET, SO_RCVTIMEO,
                                        &timeout, sizeof(timeout)) == 0,
              "recovery connection with bounded reads");
      v2::Envelope request;
      while (readFrame(socket, request)) {
        received.push_back(request);
        v2::Envelope response;
        response.set_protocol_version(Client::kProtocolVersion);
        response.set_request_id(request.request_id());
        response.set_session_id(request.session_id());
        const auto &body = request.request();
        auto *state = response.mutable_response()->mutable_state_response();
        state->set_candidate_window(v2::CANDIDATE_WINDOW_HIDDEN);
        if (body.payload_case() == v2::Request::kKeyEvent) {
          state->set_consumed(true);
          state->set_preedit(body.key_event().input());
          state->set_preedit_cursor(1);
          if (body.key_event().input() == "x")
            response.set_request_id(request.request_id() + 1);
        }
        writeFrame(socket, response);
      }
      close(socket);
    }
    close(listener);
  });
  BKDaemonConnection *connection =
      [[BKDaemonConnection alloc] initWithSocketPath:macos::string(path)
                                            launcher:^BOOL {
                                              return YES;
                                            }];
  waitReady(connection);
  NSMutableArray<BKInputSession *> *sessions = [NSMutableArray array];
  NSMutableArray<BKTestTextView *> *views = [NSMutableArray array];
  // Separate stale sessions exercise key input, commit and deactivate after
  // another session invalidates their shared transport.
  for (int i = 0; i < 4; ++i) {
    [sessions addObject:[[BKInputSession alloc] initWithConnection:connection]];
    [views addObject:[[BKTestTextView alloc]
                         initWithFrame:NSMakeRect(0, 0, 500, 300)]];
    require([sessions[i] handleEvent:key(kVK_ANSI_A, @"a")
                              client:(id<IMKTextInput>)views[i]] &&
                views[i].hasMarkedText,
            "shared sessions establish independent marked text");
  }
  require(![sessions[0] handleEvent:key(kVK_ANSI_X, @"x")
                             client:(id<IMKTextInput>)views[0]] &&
              !connection.ready && !views[0].hasMarkedText,
          "one session's invalid response disconnects the shared transport");
  waitReady(connection);
  require([sessions[1] handleEvent:key(kVK_ANSI_B, @"b")
                            client:(id<IMKTextInput>)views[1]] &&
              [views[1].string isEqualToString:@"b"] && views[1].hasMarkedText,
          "another session starts fresh and consumes its first recovery key");
  [sessions[2] commit:(id<IMKTextInput>)views[2]];
  [sessions[3] deactivate:(id<IMKTextInput>)views[3]];
  require(!views[2].hasMarkedText && views[2].string.length == 0 &&
              !views[3].hasMarkedText && views[3].string.length == 0 &&
              connection.ready && [views[1].string isEqualToString:@"b"],
          "stale commit and deactivate clear only their own marked text");
  require([sessions[1] handleEvent:key(kVK_ANSI_C, @"c")
                            client:(id<IMKTextInput>)views[1]] &&
              [views[1].string isEqualToString:@"c"],
          "stale lifecycle calls do not invalidate the recovered session");
  [sessions[1] deactivate:(id<IMKTextInput>)views[1]];
  [connection disconnect];
  server.join();
  require(
      requests[0].size() == 9 && requests[1].size() == 4,
      "stale lifecycle calls send no requests on the replacement connection");
  for (int i = 0; i < 4; ++i) {
    const auto &start = requests[0][i * 2];
    const auto &input = requests[0][i * 2 + 1];
    require(start.request().payload_case() == v2::Request::kStartSession &&
                start.request_id() == 1 &&
                input.request().payload_case() == v2::Request::kKeyEvent &&
                input.request_id() == 2 &&
                input.session_id() == start.session_id(),
            "each original session starts before its first key");
    require(requests[1][0].session_id() != start.session_id(),
            "recovery never reuses an old session ID");
  }
  require(requests[1][0].request().payload_case() ==
                  v2::Request::kStartSession &&
              requests[1][1].request().payload_case() ==
                  v2::Request::kKeyEvent &&
              requests[1][1].request().key_event().input() == "b" &&
              requests[1][2].request().payload_case() ==
                  v2::Request::kKeyEvent &&
              requests[1][2].request().key_event().input() == "c" &&
              requests[1][3].request().payload_case() ==
                  v2::Request::kEndSession &&
              requests[1][3].request().end_session().commit_composition(),
          "replacement connection receives StartSession before fresh input");
  for (std::size_t i = 0; i < requests[1].size(); ++i)
    require(requests[1][i].session_id() == requests[1][0].session_id() &&
                requests[1][i].request_id() == i + 1,
            "recovered session request IDs restart and remain ordered");
  require(unlink(path.c_str()) == 0 && rmdir(pattern.data()) == 0,
          "remove recovery socket directory");
}

static void candidateAnnotationTest() {
  BKTestTextView *view =
      [[BKTestTextView alloc] initWithFrame:NSMakeRect(0, 0, 500, 300)];
  beankey::v2::StateResponse state;
  state.set_candidate_window(beankey::v2::CANDIDATE_WINDOW_SELECTING);
  state.set_selected_candidate(1);
  auto *first = state.add_candidates();
  first->set_text("これ");
  first->set_annotation("辞書");
  first->set_index(0);
  first->set_is_regular(true);
  auto *second = state.add_candidates();
  second->set_text("これやろうかな");
  second->set_annotation("Zenzai");
  second->set_index(1);
  second->set_is_regular(true);
  BKCandidatePanel *panel = [[BKCandidatePanel alloc] init];
  beankey::macos::CandidateWindow window;
  window.update(state);
  [panel showState:state window:window client:(id<IMKTextInput>)view];
  NSButton *unselectedRow = (NSButton *)panel.contentView.subviews[0];
  NSTextField *unselectedCandidate = (NSTextField *)unselectedRow.subviews[1];
  NSTextField *unselectedAnnotation = (NSTextField *)unselectedRow.subviews[2];
  NSButton *row = (NSButton *)panel.contentView.subviews[1];
  NSTextField *candidate = (NSTextField *)row.subviews[1];
  NSTextField *annotation = (NSTextField *)row.subviews[2];
  require(candidate.frame.size.width >= candidate.fittingSize.width &&
              [annotation.stringValue isEqualToString:@"Zenzai"] &&
              annotation.frame.size.width >= annotation.fittingSize.width,
          "Zenzai annotation must fit without truncation");
  require(
      ![unselectedAnnotation.textColor isEqual:unselectedCandidate.textColor] &&
          annotation.textColor.alphaComponent <
              candidate.textColor.alphaComponent,
      "annotations must be visually quieter than candidate text");
  [panel reset];
}

static beankey::v2::StateResponse typoState(int count, int selected) {
  beankey::v2::StateResponse state;
  state.set_candidate_window(beankey::v2::CANDIDATE_WINDOW_TYPO_CORRECTION);
  state.set_input_state(beankey::v2::INPUT_STATE_TYPO_CORRECTION);
  state.set_selected_candidate(selected);
  state.set_learning_writable(true);
  state.set_lm_typo_available(true);
  for (int i = 0; i < count; ++i) {
    auto *candidate = state.add_candidates();
    candidate->set_text("候補" + std::to_string(i));
    candidate->set_annotation("訂正" + std::to_string(i));
    candidate->set_index(i);
    candidate->set_is_regular(false);
  }
  return state;
}

static void candidateTypoWindowTest() {
  BKTestTextView *view =
      [[BKTestTextView alloc] initWithFrame:NSMakeRect(0, 0, 500, 300)];
  id<IMKTextInput> client = (id<IMKTextInput>)view;
  BKCandidatePanel *panel = [[BKCandidatePanel alloc] init];
  beankey::macos::CandidateWindow window;
  for (const int count : {0, 1, 5, 9, 10, 12}) {
    auto state = typoState(count, 0);
    window.update(state);
    [panel showState:state window:window client:client];
    for (NSUInteger digit = 0; digit < 9; ++digit) {
      const auto index = [panel displayedCandidateAtRow:digit];
      if (digit < static_cast<NSUInteger>(count))
        require(index == digit, "initial typo digits match visible rows");
      else
        require(!index, "no digit mapping past the visible typo rows");
    }
    require(![panel displayedCandidateAtRow:9], "only nine numbered rows are visible");
    if (!count) {
      require(!panel.visible, "empty typo state is not displayed");
      continue;
    }
    require(!panel.canBecomeKeyWindow && !panel.canBecomeMainWindow &&
                (panel.styleMask & NSWindowStyleMaskNonactivatingPanel),
            "typo panel stays nonactivating");
    NSButton *row = (NSButton *)panel.contentView.subviews.firstObject;
    NSTextField *primary = (NSTextField *)row.subviews[1];
    NSTextField *annotation = (NSTextField *)row.subviews[2];
    require([primary.stringValue isEqualToString:@"候補0"] &&
                [annotation.stringValue isEqualToString:@"訂正0"],
            "typo rows show converted text as primary and reading as annotation");
    require([row menuForEvent:rightMouseDownEvent()] == nil,
            "typo rows must not offer candidate actions");
    auto shifted = typoState(count, count - 1);
    window.update(shifted);
    [panel showState:shifted window:window client:client];
    require([panel displayedCandidateAtRow:std::min(count - 1, 8)] == count - 1,
            "typo window reveals the selected correction");
    window = {};
    [panel reset];
    require(![panel displayedCandidateAtRow:0] && !panel.visible,
            "reset discards the typo rows and digit mappings");
  }

  auto state = typoState(12, 0);
  window.update(state);
  [panel showState:state window:window client:client];
  beankey::v2::StateResponse normal;
  normal.set_candidate_window(beankey::v2::CANDIDATE_WINDOW_SELECTING);
  normal.set_selected_candidate(0);
  normal.set_learning_writable(true);
  normal.set_lm_typo_available(true);
  auto *candidate = normal.add_candidates();
  candidate->set_text("通常候補");
  candidate->set_index(42);
  candidate->set_is_regular(true);
  window.update(normal);
  [panel showState:normal window:window client:client];
  require([panel displayedCandidateAtRow:0] == 42,
          "normal response replaces the typo rows and window origin");
  NSButton *normalRow = (NSButton *)panel.contentView.subviews.firstObject;
  NSMenu *normalMenu = [normalRow menuForEvent:rightMouseDownEvent()];
  require(normalMenu != nil && normalMenu.numberOfItems == 2,
          "regular candidates offer forget and typo-correction actions");
  [panel reset];
}

static void realDaemonTest(NSString *socketPath) {
  BKDaemonConnection *connection =
      [[BKDaemonConnection alloc] initWithSocketPath:socketPath
                                            launcher:^BOOL {
                                              return YES;
                                            }];
  waitReady(connection);
  BKInputSession *session =
      [[BKInputSession alloc] initWithConnection:connection];
  BKTestTextView *view =
      [[BKTestTextView alloc] initWithFrame:NSMakeRect(0, 0, 500, 300)];
  id<IMKTextInput> client = (id<IMKTextInput>)view;
  std::vector<double> latency;
  [session activate];
  for (int repeat = 0; repeat < 5; ++repeat) {
    for (NSString *letter in @[ @"n", @"i", @"h", @"o", @"n" ]) {
      const auto start = std::chrono::steady_clock::now();
      require([session handleEvent:key(kVK_ANSI_A, letter) client:client],
              "real daemon consumes roman input");
      latency.push_back(std::chrono::duration<double, std::milli>(
                            std::chrono::steady_clock::now() - start)
                            .count());
    }
    require(view.hasMarkedText, "real marked text");
    require([session handleEvent:key(kVK_Space, @" ") client:client],
            "real candidate selection");
    require([session handleEvent:key(kVK_Return, @"\r") client:client],
            "real commit");
    // Enter can commit only the selected clause; finish any remaining clauses
    // through the same lifecycle API used when switching input methods.
    [session commit:client];
    require(!view.hasMarkedText && view.string.length > 0,
            "real committed text");
  }
  for (NSEvent *event in optionEvents()) {
    view.string = @"";
    view.selectedRange = NSMakeRange(0, 0);
    require([session handleEvent:event client:client],
            "real daemon consumes generated Option input in Japanese");
    require([session handleEvent:key(kVK_Return, @"\r") client:client],
            "real daemon commits generated Option composition");
    [session commit:client];
    require([view.string isEqualToString:event.characters] &&
                !view.hasMarkedText,
            "Japanese Option commit preserves the native generated glyph");
  }
  require([session handleEvent:key(kVK_JIS_Eisu, @"") client:client],
          "switch to English for generated Option input");
  view.string = @"";
  view.selectedRange = NSMakeRange(0, 0);
  for (NSEvent *event in optionEvents())
    require([session handleEvent:event client:client],
            "real daemon consumes generated Option input in English");
  require([view.string isEqualToString:@"åÅ¯˘"] && !view.hasMarkedText,
          "English Option input immediately commits native generated glyphs");
  require([session handleEvent:key(kVK_JIS_Kana, @"") client:client],
          "restore Japanese after generated Option input");
  [session deactivate:client];
  [connection disconnect];
  std::sort(latency.begin(), latency.end());
  std::cout << "input milliseconds p50=" << latency[latency.size() / 2]
            << " p95=" << latency[(latency.size() * 95) / 100]
            << " max=" << latency.back() << '\n';
  std::cout << "committed=" << view.string.UTF8String << '\n';
}
int main(int argc, const char *argv[]) {
  @autoreleasepool {
    [NSApplication sharedApplication];
    [NSApp setActivationPolicy:NSApplicationActivationPolicyAccessory];
    candidateAnnotationTest();
    candidateTypoWindowTest();
    fakeDaemonTest();
    sharedConnectionRecoveryTest();
    if (argc == 2)
      realDaemonTest([NSString stringWithUTF8String:argv[1]]);
  }
}
