#include "candidate_panel.h"
#include "input_session.h"
#include "text_input.h"
#import <Carbon/Carbon.h>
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
using beankey::v2::Response;

static void require(bool value, const char *message) {
  if (!value) {
    std::cerr << message << '\n';
    std::exit(1);
  }
}

// The text client and sessions run without a WindowServer: no NSTextView,
// NSApplication, or candidate panel is created.
@interface BKHeadlessTextClient : NSObject <IMKTextInput>
@property(nonatomic, copy) NSString *documentText;
@property(nonatomic) NSRange selection;
@property(nonatomic) NSRange marked;
@end

@implementation BKHeadlessTextClient
- (instancetype)init {
  self = [super init];
  if (self) {
    _documentText = @"";
    _selection = NSMakeRange(0, 0);
    _marked = NSMakeRange(NSNotFound, NSNotFound);
  }
  return self;
}
- (BOOL)hasMarkedText {
  return _marked.location != NSNotFound;
}
- (NSRange)selectedRange {
  return _selection;
}
- (NSRange)markedRange {
  return _marked;
}
- (NSInteger)length {
  return static_cast<NSInteger>(_documentText.length);
}
- (void)insertText:(id)string replacementRange:(NSRange)replacement {
  NSString *text = [string isKindOfClass:NSAttributedString.class]
                       ? [(NSAttributedString *)string string]
                       : (NSString *)string;
  require([text isKindOfClass:NSString.class], "insertText accepts text");
  NSRange target = _selection;
  if (replacement.location != NSNotFound)
    target = replacement;
  else if (_marked.location != NSNotFound)
    target = _marked;
  _documentText = [_documentText stringByReplacingCharactersInRange:target
                                                         withString:text];
  _marked = NSMakeRange(NSNotFound, NSNotFound);
  _selection = NSMakeRange(target.location + text.length, 0);
}
- (void)setMarkedText:(id)string
       selectionRange:(NSRange)selection
     replacementRange:(NSRange)replacement {
  (void)replacement;
  NSString *text = [string isKindOfClass:NSAttributedString.class]
                       ? [(NSAttributedString *)string string]
                       : (NSString *)string;
  require([text isKindOfClass:NSString.class], "setMarkedText accepts text");
  const NSRange target =
      _marked.location != NSNotFound ? _marked : _selection;
  _documentText = [_documentText stringByReplacingCharactersInRange:target
                                                         withString:text];
  _marked = text.length ? NSMakeRange(target.location, text.length)
                        : NSMakeRange(NSNotFound, NSNotFound);
  _selection = NSMakeRange(target.location + selection.location,
                           selection.length);
}
- (NSString *)stringFromRange:(NSRange)range
                  actualRange:(NSRangePointer)actual {
  if (range.location == NSNotFound || range.location > _documentText.length)
    return nil;
  *actual = NSIntersectionRange(range, NSMakeRange(0, _documentText.length));
  return [_documentText substringWithRange:*actual];
}
- (NSAttributedString *)attributedSubstringFromRange:(NSRange)range {
  NSString *text = [self stringFromRange:range actualRange:&range];
  return text ? [[NSAttributedString alloc] initWithString:text] : nil;
}
- (NSArray *)validAttributesForMarkedText {
  return @[ NSUnderlineStyleAttributeName ];
}
- (NSDictionary *)attributesForCharacterIndex:(NSUInteger)index
                          lineHeightRectangle:(NSRect *)rect {
  (void)index;
  *rect = NSMakeRect(100, 300, 1, 20);
  return @{};
}
- (NSRect)firstRectForCharacterRange:(NSRange)range
                         actualRange:(NSRangePointer)actual {
  if (actual)
    *actual = range;
  return NSMakeRect(100, 300, 1, 20);
}
- (NSInteger)characterIndexForPoint:(NSPoint)point
                           tracking:(IMKLocationToOffsetMappingMode)mode
                      inMarkedRange:(BOOL *)inMarked {
  (void)point;
  (void)mode;
  (void)inMarked;
  return NSNotFound;
}
- (BOOL)supportsUnicode {
  return YES;
}
- (BOOL)supportsProperty:(TSMDocumentPropertyTag)property {
  (void)property;
  return NO;
}
- (void)overrideKeyboardWithKeyboardNamed:(NSString *)name {
  (void)name;
}
- (void)selectInputMode:(NSString *)mode {
  (void)mode;
}
- (NSString *)bundleIdentifier {
  return @"beanKey.tests.headless";
}
- (NSString *)uniqueClientIdentifierString {
  return NSUUID.UUID.UUIDString;
}
- (CGWindowLevel)windowLevel {
  return NSNormalWindowLevel;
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
                         const std::string &text) {
  state->set_candidate_window(beankey::v2::CANDIDATE_WINDOW_SELECTING);
  state->set_selected_candidate(0);
  auto *candidate = state->add_candidates();
  candidate->set_text(text);
  candidate->set_index(0);
  candidate->set_is_regular(true);
}

static void serve(int socket, std::vector<Envelope> &requests) {
  std::map<std::string, std::string> preedits;
  Envelope request;
  while (readFrame(socket, request)) {
    requests.push_back(request);
    require(request.body_case() == Envelope::kRequest,
            "client must only send requests");
    const auto &body = request.request();
    auto response = responseFor(request);
    auto *responseBody = response.mutable_response();
    if (body.payload_case() == Request::kKeyEvent &&
        body.key_event().input() == "e") {
      // A correlated session protocol error.
      responseBody->mutable_protocol_error()->set_code(
          beankey::v2::ProtocolError::CODE_INVALID_PAYLOAD);
      responseBody->mutable_protocol_error()->set_message("session error");
      writeFrame(socket, response);
      continue;
    }
    auto *state = responseBody->mutable_state_response();
    state->set_lm_typo_available(true);
    state->set_learning_writable(true);
    auto &preedit = preedits[request.session_id()];
    const bool mismatch =
        body.payload_case() == Request::kKeyEvent &&
        body.key_event().input() == "x";
    const bool ends = body.payload_case() == Request::kEndSession;
    const bool commits =
        body.payload_case() == Request::kSelectCandidate ||
        body.payload_case() == Request::kCommitComposition || ends ||
        (body.payload_case() == Request::kKeyEvent &&
         body.key_event().action() == beankey::v2::USER_ACTION_ENTER);
    if (mismatch) {
      // Force the transport to reject this response and disconnect.
      response.set_request_id(request.request_id() + 1);
    } else if (ends) {
      state->set_consumed(!preedit.empty());
      state->set_commit(preedit);
      state->set_reset(true);
      state->set_candidate_window(beankey::v2::CANDIDATE_WINDOW_HIDDEN);
      preedit.clear();
    } else if (commits) {
      state->set_consumed(true);
      state->set_commit(preedit);
      state->set_reset(true);
      state->set_candidate_window(beankey::v2::CANDIDATE_WINDOW_HIDDEN);
      preedit.clear();
    } else if (body.payload_case() == Request::kKeyEvent &&
               body.key_event().input() == "u") {
      // A valid passthrough key that the daemon leaves unconsumed: the active
      // preedit must survive exactly as it was.
      state->set_consumed(false);
    } else if (body.payload_case() == Request::kKeyEvent &&
               body.key_event().action() == beankey::v2::USER_ACTION_INPUT) {
      state->set_consumed(true);
      const auto input = body.key_event().input();
      preedit = (input == "b" || input == "c") ? input : "仮名😀";
    } else if (body.payload_case() == Request::kStartSession) {
      state->set_consumed(false);
      state->set_reset(true);
    } else {
      state->set_consumed(true);
    }
    if (!preedit.empty()) {
      addCandidate(state, preedit);
    }
    state->set_preedit(preedit);
    state->set_preedit_cursor(preedit == "仮名😀" ? 3
                                                : static_cast<int>(preedit.size()));
    state->set_highlighted_preedit_length(preedit.empty() ? 0 : 1);
    writeFrame(socket, response);
  }
  close(socket);
}

static void offsetsTest() {
  NSString *text = @"a日本😀e\u0301👩‍💻";
  require(beankey::macos::utf16Offset(text, 4) == 5,
          "Unicode scalar offsets must include surrogate pairs");
  require(beankey::macos::scalarOffset(text, 4) == std::nullopt,
          "Reject a UTF-16 offset inside a surrogate pair");
  for (NSUInteger scalar = 0; scalar <= 9; ++scalar) {
    const auto offset = beankey::macos::utf16Offset(text, scalar);
    require(offset && beankey::macos::scalarOffset(text, *offset) == scalar,
            "Unicode scalar/UTF-16 roundtrip");
  }
  require(!beankey::macos::utf16Offset(text, 10),
          "Reject out of range scalar offsets");
}

static int createListener(std::array<char, 64> &pattern,
                          const char *name, std::string &path) {
  std::strcpy(pattern.data(), name);
  require(mkdtemp(pattern.data()) != nullptr, "temporary socket directory");
  path = std::string(pattern.data()) + "/test.sock";
  const int listener = socket(AF_UNIX, SOCK_STREAM, 0);
  sockaddr_un address{};
  address.sun_family = AF_UNIX;
  std::strcpy(address.sun_path, path.c_str());
  require(listener >= 0 &&
              bind(listener, reinterpret_cast<sockaddr *>(&address),
                   sizeof(address)) == 0 &&
              listen(listener, 1) == 0,
          "listen");
  return listener;
}

static void sessionTest() {
  std::array<char, 64> pattern{};
  std::string path;
  const int listener =
      createListener(pattern, "/private/tmp/beankey-macos-headless.XXXXXX",
                     path);
  std::array<std::vector<Envelope>, 2> requests;
  std::thread server([listener, &requests] {
    for (auto &received : requests) {
      const int connection = accept(listener, nullptr, nullptr);
      require(connection >= 0, "accept");
      serve(connection, received);
    }
    close(listener);
  });
  BKDaemonConnection *connection =
      [[BKDaemonConnection alloc] initWithSocketPath:beankey::macos::string(path)
                                            launcher:^BOOL {
                                              return YES;
                                            }];
  waitReady(connection);
  BKInputSession *session =
      [[BKInputSession alloc] initWithConnection:connection candidatePanel:nil];
  BKHeadlessTextClient *client = [[BKHeadlessTextClient alloc] init];
  client.documentText = @"前😀後";
  client.selection = NSMakeRange(4, 0);
  const auto surrounding = beankey::macos::surroundingText(client);
  require(surrounding.available() && surrounding.text() == "前😀後" &&
              surrounding.anchor() == 3 && surrounding.cursor() == 3,
          "surrounding text uses scalar offsets at the caret");
  client.selection = NSMakeRange(3, 0);
  const auto selected = beankey::macos::surroundingText(client);
  require(selected.anchor() == 2 && selected.cursor() == 2,
          "surrounding text converts a UTF-16 caret after an emoji");
  client.selection = NSMakeRange(4, 0);

  [session activate];
  require([session handleEvent:key(kVK_ANSI_A, @"a") client:client],
          "consume input");
  require([client.documentText isEqualToString:@"前😀後仮名😀"] &&
              client.hasMarkedText &&
              NSEqualRanges(client.marked, NSMakeRange(4, 4)) &&
              client.selection.location == 8,
          "marked text is applied through the IMK client");
  require([session handleEvent:key(kVK_ANSI_1, @"1") client:client],
          "number candidate selection");
  require([client.documentText isEqualToString:@"前😀後仮名😀"] &&
              !client.hasMarkedText,
          "candidate commit inserts the selected text exactly once");
  require([session handleEvent:key(kVK_ANSI_A, @"a") client:client],
          "compose before lifecycle commit");
  require(client.hasMarkedText, "composition is active before commit");
  require(![session handleEvent:key(kVK_ANSI_U, @"u") client:client],
          "an unconsumed key returns the event");
  require([client.documentText isEqualToString:@"前😀後仮名😀仮名😀"] &&
              client.hasMarkedText,
          "an unconsumed key preserves the active marked text");
  [session commit:client];
  require([client.documentText isEqualToString:@"前😀後仮名😀仮名😀"] &&
              !client.hasMarkedText,
          "lifecycle commit replaces the marked text without duplication");
  require(![session handleEvent:key(kVK_ANSI_X, @"x") client:client],
          "a mismatched response returns the key");
  require(!connection.ready, "a mismatched response disconnects the transport");
  require([client.documentText isEqualToString:@"前😀後仮名😀仮名😀"] &&
              !client.hasMarkedText,
          "failure only clears the active marked text");

  waitReady(connection);
  require([session handleEvent:key(kVK_ANSI_B, @"b") client:client],
          "the same session object recovers through a fresh transport");
  require([client.documentText hasSuffix:@"b"] && client.hasMarkedText,
          "recovered session marks its first key");
  [session deactivate:client];
  require([client.documentText hasSuffix:@"b"] && !client.hasMarkedText,
          "deactivation commits the recovered composition once");
  [connection disconnect];
  server.join();

  require(requests[0].size() == 7,
          "first connection sends seven requests");
  const auto &start = requests[0][0];
  require(start.body_case() == Envelope::kRequest &&
              start.request().payload_case() == Request::kStartSession &&
              start.request_id() == 1 &&
              start.request().start_session().surrounding_text().available() &&
              start.request().start_session().surrounding_text().text() ==
                  "前😀後" &&
              start.request().start_session().surrounding_text().anchor() == 3 &&
              start.request().start_session().surrounding_text().cursor() == 3,
          "start session carries scalar surrounding text");
  require(requests[0][1].request().payload_case() == Request::kKeyEvent &&
              requests[0][1].request().key_event().input() == "a" &&
              requests[0][1]
                  .request()
                  .key_event()
                  .surrounding_text()
                  .available() &&
              requests[0][2].request().payload_case() ==
                  Request::kSelectCandidate &&
              requests[0][2].request().select_candidate().index() == 0 &&
              requests[0][3].request().payload_case() == Request::kKeyEvent &&
              requests[0][3].request().key_event().input() == "a" &&
              requests[0][4].request().payload_case() == Request::kKeyEvent &&
              requests[0][4].request().key_event().input() == "u" &&
              requests[0][5].request().payload_case() ==
                  Request::kCommitComposition &&
              requests[0][6].request().payload_case() == Request::kKeyEvent &&
              requests[0][6].request().key_event().input() == "x",
          "wire order covers key input, selection, commit and failure");
  for (std::size_t i = 0; i < requests[0].size(); ++i)
    require(requests[0][i].session_id() == start.session_id() &&
                requests[0][i].request_id() == i + 1,
            "an unconsumed key keeps the session ID and request order");

  require(requests[1].size() == 3, "replacement connection sends three requests");
  const auto &restart = requests[1][0];
  require(restart.request().payload_case() == Request::kStartSession &&
              restart.request_id() == 1 &&
              restart.session_id() != start.session_id(),
          "recovery starts a new session with a fresh request sequence");
  require(requests[1][1].request().payload_case() == Request::kKeyEvent &&
              requests[1][1].request().key_event().input() == "b" &&
              requests[1][2].request().payload_case() == Request::kEndSession &&
              requests[1][2].request().end_session().commit_composition(),
          "teardown commits and ends the recovered session in one request");
  for (std::size_t i = 0; i < requests[1].size(); ++i)
    require(requests[1][i].session_id() == restart.session_id() &&
                requests[1][i].request_id() == i + 1,
            "recovered session request IDs restart and remain ordered");

  require(unlink(path.c_str()) == 0 && rmdir(pattern.data()) == 0,
          "remove headless socket directory");
}

static void sharedConnectionIsolationTest() {
  std::array<char, 64> pattern{};
  std::string path;
  const int listener =
      createListener(pattern, "/private/tmp/beankey-macos-isolation.XXXXXX",
                     path);
  std::vector<Envelope> requests;
  std::thread server([listener, &requests] {
    const int connection = accept(listener, nullptr, nullptr);
    require(connection >= 0, "isolation accept");
    serve(connection, requests);
    close(listener);
  });
  BKDaemonConnection *connection =
      [[BKDaemonConnection alloc] initWithSocketPath:beankey::macos::string(path)
                                            launcher:^BOOL {
                                              return YES;
                                            }];
  waitReady(connection);
  BKInputSession *first =
      [[BKInputSession alloc] initWithConnection:connection candidatePanel:nil];
  BKInputSession *second =
      [[BKInputSession alloc] initWithConnection:connection candidatePanel:nil];
  BKHeadlessTextClient *firstClient = [[BKHeadlessTextClient alloc] init];
  BKHeadlessTextClient *secondClient = [[BKHeadlessTextClient alloc] init];
  require([first handleEvent:key(kVK_ANSI_A, @"a")
                      client:(id<IMKTextInput>)firstClient] &&
              [second handleEvent:key(kVK_ANSI_A, @"a")
                           client:(id<IMKTextInput>)secondClient] &&
              firstClient.hasMarkedText && secondClient.hasMarkedText,
          "two sessions share one connection");
  require(![first handleEvent:key(kVK_ANSI_E, @"e")
                       client:(id<IMKTextInput>)firstClient],
          "a correlated protocol error returns the key");
  require(!firstClient.hasMarkedText && connection.ready,
          "a correlated protocol error must not drop the shared connection");
  require([second handleEvent:key(kVK_ANSI_B, @"b")
                        client:(id<IMKTextInput>)secondClient] &&
              secondClient.hasMarkedText,
          "the other session keeps using the shared connection");
  require([first handleEvent:key(kVK_ANSI_C, @"c")
                       client:(id<IMKTextInput>)firstClient] &&
              firstClient.hasMarkedText,
          "the failed session starts a fresh session on the same connection");
  [second deactivate:(id<IMKTextInput>)secondClient];
  [first deactivate:(id<IMKTextInput>)firstClient];
  require([secondClient.documentText isEqualToString:@"b"] &&
              ![secondClient hasMarkedText] &&
              [firstClient.documentText isEqualToString:@"c"] &&
              ![firstClient hasMarkedText],
          "each session commits only its own composition");
  [connection disconnect];
  server.join();

  // Start, key, Start, key, failed key, key, Start, key, End, End.
  require(requests.size() == 10, "isolation request count changed");
  const auto &firstStart = requests[0];
  const auto &secondStart = requests[2];
  const auto &restart = requests[6];
  require(firstStart.session_id() != secondStart.session_id() &&
              restart.request().payload_case() == Request::kStartSession &&
              restart.session_id() != firstStart.session_id() &&
              restart.request_id() == 1,
          "the failed session restarts with a fresh session ID");
  require(requests[4].request().payload_case() == Request::kKeyEvent &&
              requests[4].request().key_event().input() == "e" &&
              requests[5].request().payload_case() == Request::kKeyEvent &&
              requests[5].session_id() == secondStart.session_id(),
          "the shared connection continued after the correlated error");
  require(requests[8].request().payload_case() == Request::kEndSession &&
              requests[8].session_id() == secondStart.session_id() &&
              requests[9].request().payload_case() == Request::kEndSession &&
              requests[9].session_id() == restart.session_id(),
          "lifecycle teardown used the single commit+end request");

  require(unlink(path.c_str()) == 0 && rmdir(pattern.data()) == 0,
          "remove isolation socket directory");
}

// A session whose state cannot be applied locally is dropped while the shared
// transport stays alive, so its daemon session must be ended without leaving an
// orphaned composition behind.
static void displayFailureEndsSessionTest() {
  std::array<char, 64> pattern{};
  std::string path;
  const int listener = createListener(
      pattern, "/private/tmp/beankey-macos-display.XXXXXX", path);
  std::vector<Envelope> requests;
  std::thread server([listener, &requests] {
    const int connection = accept(listener, nullptr, nullptr);
    require(connection >= 0, "display failure accept");
    Envelope request;
    while (readFrame(connection, request)) {
      requests.push_back(request);
      auto response = responseFor(request);
      auto *state = response.mutable_response()->mutable_state_response();
      state->set_reset(true);
      state->set_candidate_window(beankey::v2::CANDIDATE_WINDOW_HIDDEN);
      if (request.request().payload_case() == Request::kKeyEvent) {
        state->set_consumed(true);
        // No valid UTF-16 offset reaches this scalar cursor, so the local
        // marked text cannot be applied.
        state->set_preedit("あ");
        state->set_preedit_cursor(5);
      }
      writeFrame(connection, response);
    }
    close(connection);
    close(listener);
  });
  BKDaemonConnection *connection =
      [[BKDaemonConnection alloc] initWithSocketPath:beankey::macos::string(path)
                                            launcher:^BOOL {
                                              return YES;
                                            }];
  waitReady(connection);
  BKInputSession *session =
      [[BKInputSession alloc] initWithConnection:connection candidatePanel:nil];
  BKHeadlessTextClient *client = [[BKHeadlessTextClient alloc] init];
  client.documentText = @"";
  client.selection = NSMakeRange(0, 0);
  [session activate];
  require(![session handleEvent:key(kVK_ANSI_A, @"a") client:client],
          "a local display failure returns the key");
  require(!client.hasMarkedText && client.documentText.length == 0,
          "the unappliable preedit is never displayed");
  require(connection.ready,
          "a local display failure keeps the shared transport usable");
  [connection disconnect];
  server.join();

  require(requests.size() == 3 &&
              requests[0].request().payload_case() == Request::kStartSession &&
              requests[1].request().payload_case() == Request::kKeyEvent &&
              requests[2].request().payload_case() == Request::kEndSession,
          "a discarded local session ends the live daemon session first");
  require(!requests[2].request().end_session().commit_composition(),
          "the discarded session ends without committing");
  for (std::size_t i = 0; i < requests.size(); ++i)
    require(requests[i].request().payload_case() !=
                    Request::kCommitComposition &&
                requests[i].session_id() == requests[0].session_id() &&
                requests[i].request_id() == i + 1,
            "a failed local display never commits and keeps request order");
  require(unlink(path.c_str()) == 0 && rmdir(pattern.data()) == 0,
          "remove display failure socket directory");
}

// The menu must reflect learning availability and reset learning before the
// first key has attached a text client. Starting the session from that path
// must not query a text client.
static void learningMenuTest() {
  std::array<char, 64> pattern{};
  std::string path;
  const int listener = createListener(
      pattern, "/private/tmp/beankey-macos-learning.XXXXXX", path);
  std::vector<Envelope> requests;
  std::thread server([listener, &requests] {
    const int connection = accept(listener, nullptr, nullptr);
    require(connection >= 0, "learning menu accept");
    Envelope request;
    while (readFrame(connection, request)) {
      requests.push_back(request);
      auto response = responseFor(request);
      auto *state = response.mutable_response()->mutable_state_response();
      state->set_consumed(true);
      state->set_reset(true);
      state->set_learning_available(true);
      state->set_learning_writable(true);
      state->set_candidate_window(beankey::v2::CANDIDATE_WINDOW_HIDDEN);
      writeFrame(connection, response);
    }
    close(connection);
    close(listener);
  });
  BKDaemonConnection *connection =
      [[BKDaemonConnection alloc] initWithSocketPath:beankey::macos::string(path)
                                            launcher:^BOOL {
                                              return YES;
                                            }];
  waitReady(connection);
  BKInputSession *session =
      [[BKInputSession alloc] initWithConnection:connection candidatePanel:nil];
  [session refreshLearningAvailability];
  require(session.learningAvailable,
          "learning availability is known before the first key");
  [session resetLearning];
  [connection disconnect];
  server.join();

  require(requests.size() == 2 &&
              requests[0].request().payload_case() == Request::kStartSession &&
              !requests[0]
                   .request()
                   .start_session()
                   .surrounding_text()
                   .available() &&
              requests[1].request().payload_case() == Request::kResetLearning,
          "the menu path starts and resets learning without a text client");
  require(unlink(path.c_str()) == 0 && rmdir(pattern.data()) == 0,
          "remove learning menu socket directory");
}

// Digit selection must ignore Shift like Fcitx5, and stale candidate rows must
// never reach the daemon.
static void candidateGuardTest() {
  std::array<char, 64> pattern{};
  std::string path;
  const int listener = createListener(
      pattern, "/private/tmp/beankey-macos-candidates.XXXXXX", path);
  std::vector<Envelope> requests;
  std::thread server([listener, &requests] {
    const int connection = accept(listener, nullptr, nullptr);
    require(connection >= 0, "candidate guard accept");
    Envelope request;
    while (readFrame(connection, request)) {
      requests.push_back(request);
      const auto payload = request.request().payload_case();
      auto response = responseFor(request);
      auto *state = response.mutable_response()->mutable_state_response();
      if (payload == Request::kKeyEvent) {
        state->set_consumed(true);
        state->set_candidate_window(beankey::v2::CANDIDATE_WINDOW_SELECTING);
        state->set_selected_candidate(0);
        for (int index = 0; index < 2; ++index) {
          auto *candidate = state->add_candidates();
          candidate->set_text(index == 0 ? "一" : "二");
          candidate->set_index(static_cast<uint32_t>(index));
          candidate->set_is_regular(true);
        }
      } else if (payload == Request::kStartSession) {
        state->set_consumed(false);
      } else {
        state->set_consumed(true);
        state->set_reset(true);
        state->set_candidate_window(beankey::v2::CANDIDATE_WINDOW_HIDDEN);
      }
      writeFrame(connection, response);
    }
    close(connection);
    close(listener);
  });
  BKDaemonConnection *connection =
      [[BKDaemonConnection alloc] initWithSocketPath:beankey::macos::string(path)
                                            launcher:^BOOL {
                                              return YES;
                                            }];
  waitReady(connection);
  BKInputSession *session =
      [[BKInputSession alloc] initWithConnection:connection candidatePanel:nil];
  BKHeadlessTextClient *client = [[BKHeadlessTextClient alloc] init];
  require([session handleEvent:key(kVK_ANSI_A, @"a") client:client],
          "candidate guard input");
  require(![session selectCandidate:9],
          "a stale candidate index must be ignored");
  require(requests.size() == 2, "a stale candidate index sends no request");
  require([session selectCandidate:1], "a live candidate index selects");
  require(requests.size() == 3 &&
              requests[2].request().payload_case() ==
                  Request::kSelectCandidate &&
              requests[2].request().select_candidate().index() == 1,
          "the live candidate index is sent exactly once");
  require(![session selectCandidate:0],
          "an index from the previous list is stale after a reset");
  require(requests.size() == 3,
          "a stale candidate index after reset sends no request");

  require([session handleEvent:key(kVK_ANSI_A, @"a") client:client],
          "input before the shifted digit");
  require([session handleEvent:key(kVK_ANSI_1, @"1",
                                   NSEventModifierFlagShift, @"1")
                             client:client],
          "Shift+1 is forwarded as text input");
  require(requests.size() == 5 &&
              requests[4].request().payload_case() == Request::kKeyEvent &&
              requests[4].request().key_event().input() == "1" &&
              requests[4].request().key_event().shift(),
          "Shift+1 must not select a candidate");

  [session forgetCandidate:1];
  require(requests.size() == 6 &&
              requests[5].request().payload_case() ==
                  Request::kForgetCandidate &&
              requests[5].request().forget_candidate().index() == 1,
          "a live forget index is sent");
  [session forgetCandidate:7];
  require(requests.size() == 6,
          "a stale forget index sends no request");

  [connection disconnect];
  server.join();
  require(unlink(path.c_str()) == 0 && rmdir(pattern.data()) == 0,
          "remove candidate guard socket directory");
}

// A retained candidate window must stay inside a shrunken list so the panel
// never renders empty rows.
static void candidateWindowClampTest() {
  beankey::macos::CandidateWindow window;

  beankey::v2::StateResponse wide;
  wide.set_candidate_window(beankey::v2::CANDIDATE_WINDOW_SELECTING);
  wide.set_selected_candidate(19);
  for (int index = 0; index < 20; ++index) {
    auto *candidate = wide.add_candidates();
    candidate->set_text("候補" + std::to_string(index));
    candidate->set_index(static_cast<uint32_t>(index));
    candidate->set_is_regular(true);
  }
  window.update(wide);
  const auto revealed = window.candidateForDigit(wide, 0);
  require(revealed && *revealed == 11,
          "selection reveals the expected candidate window");

  beankey::v2::StateResponse shrunk;
  shrunk.set_candidate_window(beankey::v2::CANDIDATE_WINDOW_SELECTING);
  shrunk.set_selected_candidate(-1);
  for (int index = 0; index < 3; ++index) {
    auto *candidate = shrunk.add_candidates();
    candidate->set_text("縮小" + std::to_string(index));
    candidate->set_index(static_cast<uint32_t>(index));
    candidate->set_is_regular(true);
  }
  window.update(shrunk);
  const auto first = window.candidateForDigit(shrunk, 0);
  require(first && *first == 0,
          "a shrunken list without selection resets the window to the first row");
  require(!window.candidateForDigit(shrunk, 3),
          "the shrunken window has only three rows");

  shrunk.set_candidate_window(beankey::v2::CANDIDATE_WINDOW_PREVIEW);
  window.update(shrunk);
  require(window.end() - window.begin() == 1 &&
              !window.candidateForDigit(shrunk, 0),
          "a preview shows one candidate without capturing digits");
}

int main() {
  @autoreleasepool {
    offsetsTest();
    sessionTest();
    sharedConnectionIsolationTest();
    displayFailureEndsSessionTest();
    learningMenuTest();
    candidateGuardTest();
    candidateWindowClampTest();
  }
  return 0;
}
