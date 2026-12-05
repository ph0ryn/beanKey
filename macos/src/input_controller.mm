#include "input_controller.h"
#include "daemon_connection.h"
#include "input_session.h"
#import <AppKit/NSWorkspace.h>

#include <atomic>

namespace {
// Model setup targets accepted by `beankey setup`.
NSString *const kZenzaiTarget = @"zenzai";
NSString *const kLmTypoTarget = @"lm-typo";
NSString *const kZenzaiModelPath = @"zenzai/model.gguf";
NSString *const kLmTypoDirectory = @"lm-typo";
NSString *const kSetupLogDirectory = @"Library/Logs/beanKey";
NSString *const kSetupLogFile = @"setup.log";

// The installed files of the typo correction model, as laid out by
// `beankey setup lm-typo` under the models directory.
NSArray<NSString *> *lmTypoModelFiles() {
  return @[
    @"lm_c_abc.marisa", @"lm_c_bc.marisa", @"lm_r_xbx.marisa",
    @"lm_u_abx.marisa", @"lm_u_xbc.marisa"
  ];
}

// `beankey setup` is process-global, so the duplicate-run guards are shared by
// every input controller the server creates for its text clients.
std::atomic<bool> zenzaiSetupRunning{false};
std::atomic<bool> lmTypoSetupRunning{false};
} // namespace

@implementation BKInputController {
  BKInputSession *_session;
}
- (id)initWithServer:(IMKServer *)server
            delegate:(id)delegate
              client:(id)client {
  self = [super initWithServer:server delegate:delegate client:client];
  if (self)
    _session = [[BKInputSession alloc]
        initWithConnection:BKDaemonConnection.sharedConnection];
  return self;
}
- (NSUInteger)recognizedEvents:(id)sender {
  (void)sender;
  return NSEventMaskKeyDown;
}
- (void)activateServer:(id)sender {
  // No synchronous client text queries during activation (notably Chromium).
  [sender overrideKeyboardWithKeyboardNamed:@"com.apple.keylayout.US"];
  [_session activate];
}
- (BOOL)handleEvent:(NSEvent *)event client:(id)sender {
  return [_session handleEvent:event client:sender];
}
- (void)commitComposition:(id)sender {
  [_session commit:sender];
}
- (void)deactivateServer:(id)sender {
  [_session deactivate:sender];
}
- (void)inputControllerWillClose {
  [_session deactivate:self.client];
}
- (void)addSetupItemToMenu:(NSMenu *)menu
                     title:(NSString *)title
              runningTitle:(NSString *)runningTitle
                    action:(SEL)action
                 installed:(BOOL)installed
                   running:(BOOL)running {
  NSMenuItem *item = [menu addItemWithTitle:running ? runningTitle : title
                                     action:action
                              keyEquivalent:@""];
  item.target = self;
  item.state = installed ? NSControlStateValueOn : NSControlStateValueOff;
  item.enabled = !running;
}
- (NSMenu *)menu {
  // The learning flags are only known after StartSession. Refresh them from the
  // menu path, which is a user action and never part of activation, so no
  // synchronous text-client query is added to the Chromium-sensitive path.
  [_session refreshLearningAvailability];
  NSMenu *menu = [[NSMenu alloc] initWithTitle:@"beanKey"];
  NSString *modelsDirectory =
      [BKDaemonConnection modelsDirectoryForHome:NSHomeDirectory()];
  NSFileManager *files = [NSFileManager defaultManager];
  BOOL zenzaiInstalled = [files
      fileExistsAtPath:[modelsDirectory
                           stringByAppendingPathComponent:kZenzaiModelPath]];
  BOOL lmTypoInstalled = YES;
  for (NSString *name in lmTypoModelFiles()) {
    lmTypoInstalled =
        lmTypoInstalled &&
        [files
            fileExistsAtPath:[[modelsDirectory
                                 stringByAppendingPathComponent:kLmTypoDirectory]
                                stringByAppendingPathComponent:name]];
  }
  [self addSetupItemToMenu:menu
                     title:@"Zenzai モデルをセットアップ…"
              runningTitle:@"Zenzai モデルをセットアップ中…"
                    action:@selector(setupZenzaiModel:)
                 installed:zenzaiInstalled
                   running:zenzaiSetupRunning.load()];
  [self addSetupItemToMenu:menu
                     title:@"入力訂正モデルをセットアップ…"
              runningTitle:@"入力訂正モデルをセットアップ中…"
                    action:@selector(setupLmTypoModel:)
                 installed:lmTypoInstalled
                   running:lmTypoSetupRunning.load()];
  [menu addItem:[NSMenuItem separatorItem]];
  NSMenuItem *reset = [menu addItemWithTitle:@"学習データを消去"
                                      action:@selector(resetLearning:)
                               keyEquivalent:@""];
  reset.target = self;
  reset.enabled = _session.learningAvailable;
  NSMenuItem *github = [menu addItemWithTitle:@"GitHub"
                                       action:@selector(openGitHub:)
                                keyEquivalent:@""];
  github.target = self;
  menu.autoenablesItems = NO;
  return menu;
}
- (void)setupZenzaiModel:(id)sender {
  (void)sender;
  [self startSetupForTarget:kZenzaiTarget
                      label:@"Zenzai モデルをセットアップ"
                    running:&zenzaiSetupRunning];
}
- (void)setupLmTypoModel:(id)sender {
  (void)sender;
  [self startSetupForTarget:kLmTypoTarget
                      label:@"入力訂正モデルをセットアップ"
                    running:&lmTypoSetupRunning];
}
- (void)startSetupForTarget:(NSString *)target
                      label:(NSString *)label
                    running:(std::atomic<bool> *)running {
  if (running->exchange(true)) {
    NSLog(@"beanKey: %@ is already running", label);
    return;
  }
  NSURL *cli = [BKDaemonConnection cliURLForBundle:NSBundle.mainBundle];
  NSString *logPath = [self setupLogPath];
  if (!cli || !logPath) {
    NSLog(@"beanKey: cannot start %@", label);
    running->store(false);
    return;
  }
  NSArray<NSString *> *arguments = @[ @"setup", target ];
  // Setup downloads and verifies models, so it must never block the main
  // thread or input handling.
  dispatch_async(dispatch_get_global_queue(QOS_CLASS_UTILITY, 0), ^{
    NSError *error = nil;
    NSFileHandle *log = [NSFileHandle fileHandleForWritingAtPath:logPath];
    if (!log) {
      NSLog(@"beanKey: cannot open setup log: %@", logPath);
      running->store(false);
      return;
    }
    [log seekToEndOfFile];
    NSTask *task = [[NSTask alloc] init];
    task.executableURL = cli;
    task.arguments = arguments;
    task.standardOutput = log;
    task.standardError = log;
    if (![task launchAndReturnError:&error]) {
      NSLog(@"beanKey: %@ could not start: %@", label, error);
      [log closeFile];
      running->store(false);
      return;
    }
    [task waitUntilExit];
    const int status = task.terminationStatus;
    [log closeFile];
    if (status == 0) {
      NSLog(@"beanKey: %@ finished", label);
      dispatch_async(dispatch_get_main_queue(), ^{
        // Setup stopped the running daemon so it reloads the new models; drop
        // the stale client so the next key starts a daemon that has them.
        [BKDaemonConnection.sharedConnection disconnect];
      });
    } else {
      NSLog(@"beanKey: %@ failed with exit status %d; see %@", label, status,
            logPath);
    }
    running->store(false);
  });
}
- (NSString *)setupLogPath {
  NSFileManager *files = [NSFileManager defaultManager];
  NSString *directory =
      [NSHomeDirectory() stringByAppendingPathComponent:kSetupLogDirectory];
  NSError *error = nil;
  if (![files createDirectoryAtPath:directory
        withIntermediateDirectories:YES
                         attributes:@{
                           NSFilePosixPermissions : @0700
                         }
                              error:&error]) {
    NSLog(@"beanKey: cannot create log directory: %@", error);
    return nil;
  }
  NSString *path = [directory stringByAppendingPathComponent:kSetupLogFile];
  if (![files fileExistsAtPath:path] &&
      ![files createFileAtPath:path
                      contents:nil
                    attributes:@{
                      NSFilePosixPermissions : @0600
                    }]) {
    NSLog(@"beanKey: cannot create setup log");
    return nil;
  }
  return path;
}
- (void)resetLearning:(id)sender {
  (void)sender;
  [_session resetLearning];
}
- (void)openGitHub:(id)sender {
  (void)sender;
  NSURL *url = [NSURL URLWithString:@"https://github.com/ph0ryn/beanKey"];
  if (![[NSWorkspace sharedWorkspace] openURL:url])
    NSLog(@"beanKey: could not open GitHub");
}
@end
