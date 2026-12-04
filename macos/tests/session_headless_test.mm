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

static void require(bool value, const char *message) {
  if (!value) {
    std::cerr << message << '\n';
    std::exit(1);
  }
}

// A headless IMK client. NSTextView and NSApplication are deliberately avoided
// so this test can run without a WindowServer.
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

static bool readFrame(int socket, beankey::v1::Envelope &envelope) {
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

static void writeFrame(int socket, const beankey::v1::Envelope &envelope) {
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

static void serve(int socket,
                  std::vector<beankey::v1::Envelope> &requests) {
  using namespace beankey;
  std::map<std::string, std::string> preedits;
  v1::Envelope request;
  while (readFrame(socket, request)) {
    requests.push_back(request);
    v1::Envelope response;
    response.set_protocol_version(1);
    response.set_request_id(request.request_id());
    response.set_session_id(request.session_id());
    auto *state = response.mutable_state_response();
    state->set_consumed(true);
    state->set_selected_candidate(-1);
    state->set_candidate_window(v1::CANDIDATE_WINDOW_HIDDEN);
    auto &preedit = preedits[request.session_id()];
    const bool mismatch =
        request.has_key_event() && request.key_event().text() == "x";
    const bool commits =
        request.has_select_candidate() || request.has_commit_composition() ||
        (request.has_key_event() &&
         request.key_event().action() == v1::USER_ACTION_ENTER);
    if (mismatch) {
      // Force the transport to reject this response and disconnect.
      response.set_request_id(request.request_id() + 1);
    } else if (commits) {
      state->set_commit(preedit);
      preedit.clear();
    } else if (request.has_key_event() &&
               request.key_event().action() == v1::USER_ACTION_INPUT) {
      preedit = request.key_event().input() == "b" ? "b" : "仮名😀";
    }
    if (!preedit.empty()) {
      state->set_candidate_window(v1::CANDIDATE_WINDOW_SELECTING);
      state->set_selected_candidate(0);
      auto *candidate = state->add_candidates();
      candidate->set_text(preedit);
      candidate->set_index(0);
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

static void sessionTest() {
  using namespace beankey;
  std::array<char, 64> pattern{};
  std::strcpy(pattern.data(), "/private/tmp/beankey-macos-headless.XXXXXX");
  require(mkdtemp(pattern.data()) != nullptr, "temporary socket directory");
  const std::string path = std::string(pattern.data()) + "/test.sock";
  const int listener = socket(AF_UNIX, SOCK_STREAM, 0);
  sockaddr_un address{};
  address.sun_family = AF_UNIX;
  std::strcpy(address.sun_path, path.c_str());
  require(listener >= 0 &&
              bind(listener, reinterpret_cast<sockaddr *>(&address),
                   sizeof(address)) == 0 &&
              listen(listener, 1) == 0,
          "listen");
  std::array<std::vector<v1::Envelope>, 2> requests;
  std::thread server([listener, &requests] {
    for (auto &received : requests) {
      const int socket = accept(listener, nullptr, nullptr);
      require(socket >= 0, "accept");
      serve(socket, received);
    }
    close(listener);
  });
  BKDaemonConnection *connection =
      [[BKDaemonConnection alloc] initWithSocketPath:macos::string(path)
                                            launcher:^{
                                            }];
  waitReady(connection);
  BKInputSession *session =
      [[BKInputSession alloc] initWithConnection:connection];
  BKHeadlessTextClient *client = [[BKHeadlessTextClient alloc] init];
  client.documentText = @"前😀後";
  client.selection = NSMakeRange(4, 0);
  const auto surrounding = macos::surroundingText(client);
  require(surrounding.available() && surrounding.text() == "前😀後" &&
              surrounding.anchor() == 3 && surrounding.cursor() == 3,
          "surrounding text uses scalar offsets at the caret");
  client.selection = NSMakeRange(3, 0);
  const auto selected = macos::surroundingText(client);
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

  require(requests[0].size() == 6, "first connection sends six requests");
  const auto &start = requests[0][0];
  require(start.has_start_session() && start.request_id() == 1 &&
              start.start_session().surrounding_text().available() &&
              start.start_session().surrounding_text().text() == "前😀後" &&
              start.start_session().surrounding_text().anchor() == 3 &&
              start.start_session().surrounding_text().cursor() == 3,
          "start session carries scalar surrounding text");
  require(requests[0][1].has_key_event() &&
              requests[0][1].key_event().input() == "a" &&
              requests[0][1].key_event().surrounding_text().available() &&
              requests[0][2].has_select_candidate() &&
              requests[0][2].select_candidate().index() == 0 &&
              requests[0][3].has_key_event() &&
              requests[0][4].has_commit_composition() &&
              requests[0][5].has_key_event() &&
              requests[0][5].key_event().input() == "x",
          "wire order covers key input, selection, commit and failure");
  for (std::size_t i = 0; i < requests[0].size(); ++i)
    require(requests[0][i].session_id() == start.session_id() &&
                requests[0][i].request_id() == i + 1,
            "first connection request IDs are ordered");

  require(requests[1].size() == 4, "replacement connection sends four requests");
  const auto &restart = requests[1][0];
  require(restart.has_start_session() && restart.request_id() == 1 &&
              restart.session_id() != start.session_id(),
          "recovery starts a new session with a fresh request sequence");
  require(requests[1][1].has_key_event() &&
              requests[1][1].key_event().input() == "b" &&
              requests[1][2].has_commit_composition() &&
              requests[1][3].has_end_session(),
          "recovered session forwards input, commit and end session");
  for (std::size_t i = 0; i < requests[1].size(); ++i)
    require(requests[1][i].session_id() == restart.session_id() &&
                requests[1][i].request_id() == i + 1,
            "recovered session request IDs restart and remain ordered");

  require(unlink(path.c_str()) == 0 && rmdir(pattern.data()) == 0,
          "remove headless socket directory");
}

int main() {
  @autoreleasepool {
    offsetsTest();
    sessionTest();
  }
  return 0;
}
