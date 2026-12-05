#include "daemon_connection.h"
#include "key_event.h"
#include "text_input.h"
#import <Carbon/Carbon.h>
#include <array>
#include <cstdlib>
#include <cstring>
#include <iostream>
#include <poll.h>
#include <string>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

void require(bool value, const char *message) {
  if (!value) {
    std::cerr << message << '\n';
    std::exit(1);
  }
}
NSEvent *event(unsigned short code, NSString *characters, NSString *raw,
               NSEventModifierFlags modifiers = 0) {
  return [NSEvent keyEventWithType:NSEventTypeKeyDown
                          location:NSZeroPoint
                     modifierFlags:modifiers
                         timestamp:0
                      windowNumber:0
                           context:nil
                        characters:characters
       charactersIgnoringModifiers:raw
                         isARepeat:NO
                           keyCode:code];
}
// Answer the surrounding-text queries the same way an IMK client would.
@interface BKTestDocument : NSObject
@property(nonatomic, copy) NSString *string;
@property(nonatomic) NSRange selectedRange;
@property(nonatomic) NSRange markedRange;
@end
@implementation BKTestDocument
- (NSString *)stringFromRange:(NSRange)range
                  actualRange:(NSRangePointer)actual {
  if (range.location > self.string.length)
    return nil;
  *actual = NSIntersectionRange(range, NSMakeRange(0, self.string.length));
  return [self.string substringWithRange:*actual];
}
@end

BOOL waitFor(BOOL (^condition)(void), NSTimeInterval timeout) {
  NSDate *deadline = [NSDate dateWithTimeIntervalSinceNow:timeout];
  while (!condition() && deadline.timeIntervalSinceNow > 0)
    [[NSRunLoop currentRunLoop]
        runUntilDate:[NSDate dateWithTimeIntervalSinceNow:0.01]];
  return condition();
}
NSString *repeated(NSString *unit, NSUInteger count) {
  NSMutableString *text = [NSMutableString string];
  for (NSUInteger index = 0; index < count; ++index)
    [text appendString:unit];
  return text;
}
NSString *emoji() {
  const unichar pair[] = {0xd83d, 0xde00}; // U+1F600
  return [NSString stringWithCharacters:pair length:2];
}
// A fixed 1024 code unit window must never hand the daemon an isolated
// surrogate, which would invalidate every offset in the surrounding text.
void surroundingTextBoundaryTest() {
  using namespace beankey;
  BKTestDocument *document = [[BKTestDocument alloc] init];
  document.markedRange = NSMakeRange(NSNotFound, NSNotFound);

  // Both edges of the window split a pair: the leading low surrogate lands on
  // selection.location - 1024 and the trailing high surrogate on the last
  // lookahead code unit.
  {
    NSMutableString *text = [NSMutableString string];
    [text appendString:@"ab"];
    [text appendString:emoji()];               // 2 = high, 3 = low
    [text appendString:repeated(@"あ", 2046)]; // 4 ... 2049
    [text appendString:emoji()];               // 2050 = high, 2051 = low
    document.string = text;
    document.selectedRange = NSMakeRange(1027, 0); // window starts at index 3
    const auto result = macos::surroundingText((id<IMKTextInput>)document);
    require(result.available(), "a split surrogate pair must not hide the text");
    require(result.text() == repeated(@"あ", 2046).UTF8String,
            "orphaned surrogate halves are trimmed from both window edges");
    require(result.anchor() == 1023 && result.cursor() == 1023,
            "offsets follow the code unit dropped from the window start");
  }

  // Only the trailing edge splits a pair, so the payload stays valid UTF-8
  // while the anchor keeps its distance from the selection.
  {
    NSMutableString *text = [NSMutableString string];
    [text appendString:repeated(@"a", 2047)];
    [text appendString:emoji()]; // 2047 = high, 2048 = low
    document.string = text;
    document.selectedRange = NSMakeRange(1024, 0); // window starts at index 0
    const auto result = macos::surroundingText((id<IMKTextInput>)document);
    require(result.available() &&
                result.text() == repeated(@"a", 2047).UTF8String &&
                result.anchor() == 1024 && result.cursor() == 1024,
            "a trailing high surrogate is dropped without shifting offsets");
  }
}
// A cancelled prepare must stop polling for the daemon: a stale client that
// connects and immediately disappears looks like the last client leaving and
// shuts down the daemon the replacement attempt just started.
void prepareCancellationTest() {
  std::array<char, 64> pattern{};
  std::strcpy(pattern.data(), "/private/tmp/beankey-macos-prepare.XXXXXX");
  require(mkdtemp(pattern.data()) != nullptr, "temporary prepare directory");
  const std::string path = std::string(pattern.data()) + "/test.sock";
  __block int launches = 0;
  BKDaemonConnection *connection = [[BKDaemonConnection alloc]
      initWithSocketPath:[NSString stringWithUTF8String:path.c_str()]
                launcher:^BOOL {
                  ++launches;
                  return YES;
                }];
  [connection prepare];
  require(waitFor(^{
            return launches > 0;
          }, 5.0),
          "the first attempt reaches the launcher");
  [connection disconnect];
  require(!connection.ready, "disconnect cancels the pending attempt");
  // Let a cancelled attempt notice the cancellation before the daemon appears,
  // so only a still-polling preparation can reach the socket below.
  [[NSRunLoop currentRunLoop]
      runUntilDate:[NSDate dateWithTimeIntervalSinceNow:0.5]];
  const int listener = socket(AF_UNIX, SOCK_STREAM, 0);
  sockaddr_un address{};
  address.sun_family = AF_UNIX;
  std::strcpy(address.sun_path, path.c_str());
  require(listener >= 0 &&
              bind(listener, reinterpret_cast<sockaddr *>(&address),
                   sizeof(address)) == 0 &&
              listen(listener, 1) == 0,
          "prepare listener");
  bool connected = false;
  for (int attempt = 0; attempt < 100 && !connected; ++attempt) {
    pollfd pending{listener, POLLIN, 0};
    connected = poll(&pending, 1, 0) > 0;
    [[NSRunLoop currentRunLoop]
        runUntilDate:[NSDate dateWithTimeIntervalSinceNow:0.01]];
  }
  require(!connected, "a cancelled preparation never connects");
  [connection prepare];
  require(waitFor(^{
            return connection.ready;
          }, 5.0),
          "a replacement attempt starts immediately after disconnect");
  require(launches == 1, "a cancelled attempt never restarts the daemon");
  [connection disconnect];
  close(listener);
  unlink(path.c_str());
  rmdir(pattern.data());
}

void controlShortcuts() {
  using namespace beankey::v2;
  struct Shortcut {
    unsigned short code;
    NSString *logical;
    UserAction action;
    bool editSegment = false;
  };
  const Shortcut shortcuts[] = {
      {kVK_ANSI_H, @"h", USER_ACTION_BACKSPACE},
      {kVK_ANSI_P, @"p", USER_ACTION_UP},
      {kVK_ANSI_M, @"m", USER_ACTION_ENTER},
      {kVK_ANSI_N, @"n", USER_ACTION_DOWN},
      {kVK_ANSI_F, @"f", USER_ACTION_RIGHT},
      {kVK_ANSI_I, @"i", USER_ACTION_LEFT, true},
      {kVK_ANSI_O, @"o", USER_ACTION_RIGHT, true},
      {kVK_ANSI_L, @"l", USER_ACTION_FULL_WIDTH_ROMAN},
      {kVK_ANSI_J, @"j", USER_ACTION_HIRAGANA},
      {kVK_ANSI_K, @"k", USER_ACTION_KATAKANA},
      {kVK_ANSI_Semicolon, @";", USER_ACTION_HALF_WIDTH_KATAKANA},
      {kVK_ANSI_Semicolon, @":", USER_ACTION_HALF_WIDTH_ROMAN},
      {kVK_ANSI_Quote, @"'", USER_ACTION_HALF_WIDTH_ROMAN},
  };
  const auto check = [](unsigned short code, NSString *logical,
                        NSEventModifierFlags modifiers, UserAction action,
                        bool shift) {
    const auto key = beankey::macos::keyEvent(
        event(code, logical, logical, modifiers));
    require(key.action() == action && key.shift() == shift && !key.option(),
            "Control shortcut matches pinned Desktop action and modifiers");
  };
  for (const auto &shortcut : shortcuts) {
    for (NSString *logical in @[shortcut.logical,
                               shortcut.logical.uppercaseString]) {
      for (const auto modifiers : std::array<NSEventModifierFlags, 2>{
               NSEventModifierFlagControl,
               NSEventModifierFlagControl | NSEventModifierFlagCapsLock}) {
        check(shortcut.code, logical, modifiers, shortcut.action,
              shortcut.editSegment);
      }
      check(shortcut.code, logical,
            NSEventModifierFlagControl | NSEventModifierFlagShift,
            USER_ACTION_CONSUME, true);
      check(shortcut.code, logical,
            NSEventModifierFlagControl | NSEventModifierFlagOption,
            USER_ACTION_UNSPECIFIED, false);
    }
  }
  for (NSString *logical in @[@"u", @"U"]) {
    check(kVK_ANSI_U, logical,
          NSEventModifierFlagControl | NSEventModifierFlagShift,
          USER_ACTION_START_UNICODE_INPUT, true);
    check(kVK_ANSI_U, logical,
          NSEventModifierFlagControl | NSEventModifierFlagCapsLock,
          USER_ACTION_CONSUME, false);
    check(kVK_ANSI_U, logical,
          NSEventModifierFlagControl | NSEventModifierFlagOption |
              NSEventModifierFlagShift,
          USER_ACTION_UNSPECIFIED, true);
  }
  for (const auto code : std::array<unsigned short, 6>{
           kVK_Return, kVK_Space, kVK_LeftArrow, kVK_F6, kVK_ANSI_1, kVK_ANSI_Q}) {
    check(code, @"", NSEventModifierFlagControl, USER_ACTION_CONSUME, false);
  }
  check(kVK_Delete, @"", NSEventModifierFlagControl, USER_ACTION_FORGET, false);
  check(kVK_Delete, @"",
        NSEventModifierFlagControl | NSEventModifierFlagShift,
        USER_ACTION_FORGET, true);
  check(kVK_Delete, @"",
        NSEventModifierFlagControl | NSEventModifierFlagOption,
        USER_ACTION_UNSPECIFIED, false);
}

int main() {
  @autoreleasepool {
    using namespace beankey;
    controlShortcuts();
    surroundingTextBoundaryTest();
    prepareCancellationTest();
    NSString *text = @"a日本😀e\u0301👩‍💻";
    require(macos::utf16Offset(text, 4) == 5,
            "Unicode scalar offsets must include surrogate pairs");
    require(macos::scalarOffset(text, 4) == std::nullopt,
            "Reject a UTF-16 offset inside a surrogate pair");
    for (NSUInteger scalar = 0; scalar <= 9; ++scalar) {
      const auto offset = macos::utf16Offset(text, scalar);
      require(offset && macos::scalarOffset(text, *offset) == scalar,
              "Unicode scalar/UTF-16 roundtrip");
    }
    require(!macos::utf16Offset(text, 10),
            "Reject out of range scalar offsets");
    const auto hyphen = macos::keyEvent(event(kVK_ANSI_Minus, @"-", @"-"));
    require(hyphen.action() == v2::USER_ACTION_INPUT &&
                hyphen.input() == "-" && hyphen.logical_text() == "-",
            "Hyphen reaches the daemon without Japanese normalization");
    require(macos::keyEvent(event(kVK_Return, @"\r", @"\r")).action() ==
                v2::USER_ACTION_ENTER,
            "Return");
    require(macos::keyEvent(event(kVK_ForwardDelete, @"", @"")).action() ==
                v2::USER_ACTION_UNSPECIFIED,
            "Forward delete passes through like Fcitx5");
    require(macos::keyEvent(
                event(kVK_ANSI_U, @"U", @"U",
                      NSEventModifierFlagControl | NSEventModifierFlagShift))
                    .action() == v2::USER_ACTION_START_UNICODE_INPUT,
            "Ctrl Shift U");
    const auto option = macos::keyEvent(
        event(kVK_ANSI_A, @"å", @"a", NSEventModifierFlagOption));
    require(option.action() == v2::USER_ACTION_INPUT && option.option() &&
                option.input() == "å" && option.logical_text() == "a",
            "Option preserves generated text separately from its logical key");
    const auto shiftedOption = macos::keyEvent(
        event(kVK_ANSI_A, @"Å", @"A",
              NSEventModifierFlagOption | NSEventModifierFlagShift));
    require(shiftedOption.option() && shiftedOption.shift() &&
                shiftedOption.input() == "Å" &&
                shiftedOption.logical_text() == "A",
            "Shift Option preserves generated text and shifted logical text");
    const auto optionMinus = macos::keyEvent(
        event(kVK_ANSI_Minus, @"¯", @"-", NSEventModifierFlagOption));
    require(optionMinus.input() == "¯" && optionMinus.logical_text() == "-",
            "Option punctuation remains generated input until daemon handling");
    const auto shiftedOptionPeriod = macos::keyEvent(
        event(kVK_ANSI_Period, @"˘", @">",
              NSEventModifierFlagOption | NSEventModifierFlagShift));
    require(shiftedOptionPeriod.input() == "˘" &&
                shiftedOptionPeriod.logical_text() == ">",
            "Option-stripped punctuation retains Shift for direct fullwidth");
    require(macos::keyEvent(
                event(kVK_ANSI_C, @"c", @"c", NSEventModifierFlagCommand))
                    .action() == v2::USER_ACTION_UNSPECIFIED,
            "Command shortcuts pass through");
    require(macos::keyEvent(event(kVK_JIS_Kana, @"", @"")).action() ==
                v2::USER_ACTION_KANA,
            "Kana key");
    require(macos::keyEvent(event(kVK_JIS_Eisu, @"", @"")).action() ==
                v2::USER_ACTION_EISU,
            "Eisu key");
    require(macos::keyEvent(
                event(kVK_ANSI_I, @"i", @"i", NSEventModifierFlagControl))
                .shift(),
            "Ctrl I changes clause boundary like Fcitx5");
  }
}
