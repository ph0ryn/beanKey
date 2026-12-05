#include "daemon_connection.h"
#include "input_controller.h"
#import <AppKit/NSWorkspace.h>
#include <cstdlib>
#include <iostream>
#import <objc/runtime.h>

static NSURL *openedURL;

static BOOL captureOpenURL(id workspace, SEL selector, NSURL *url) {
  (void)workspace;
  (void)selector;
  openedURL = url;
  return YES;
}

static void require(bool value, const char *message) {
  if (!value) {
    std::cerr << message << '\n';
    std::exit(1);
  }
}

static BOOL fileExists(NSString *directory, NSString *name) {
  return [[NSFileManager defaultManager]
      fileExistsAtPath:[directory stringByAppendingPathComponent:name]];
}

int main() {
  @autoreleasepool {
    BKInputController *controller = [BKInputController new];
    NSMenu *menu = [controller menu];
    NSString *models =
        [BKDaemonConnection modelsDirectoryForHome:NSHomeDirectory()];

    NSMenuItem *zenzai = [menu itemAtIndex:0];
    require([zenzai.title isEqualToString:@"Zenzai モデルをセットアップ…"],
            "Zenzai setup menu label");
    require(zenzai.enabled && zenzai.target == controller &&
                zenzai.action == @selector(setupZenzaiModel:),
            "Zenzai setup menu action");
    require(zenzai.state ==
                (fileExists(models, @"zenzai/model.gguf")
                     ? NSControlStateValueOn
                     : NSControlStateValueOff),
            "Zenzai setup menu state");

    NSMenuItem *lmTypo = [menu itemAtIndex:1];
    require([lmTypo.title isEqualToString:@"入力訂正モデルをセットアップ…"],
            "Typo correction setup menu label");
    require(lmTypo.enabled && lmTypo.target == controller &&
                lmTypo.action == @selector(setupLmTypoModel:),
            "Typo correction setup menu action");
    BOOL lmTypoInstalled = YES;
    for (NSString *name in @[
           @"lm_c_abc.marisa", @"lm_c_bc.marisa", @"lm_r_xbx.marisa",
           @"lm_u_abx.marisa", @"lm_u_xbc.marisa"
    ]) {
      lmTypoInstalled =
          lmTypoInstalled &&
          fileExists([models stringByAppendingPathComponent:@"lm-typo"], name);
    }
    require(lmTypo.state ==
                (lmTypoInstalled ? NSControlStateValueOn
                                 : NSControlStateValueOff),
            "Typo correction setup menu state");

    require([[menu itemAtIndex:2] isSeparatorItem],
            "Model setup commands are separated from the other commands");
    NSMenuItem *reset = [menu itemAtIndex:3];
    require([reset.title isEqualToString:@"学習データを消去"],
            "Learning reset menu label");
    require(reset.target == controller &&
                reset.action == @selector(resetLearning:),
            "Learning reset menu action");
    NSMenuItem *github = [menu itemAtIndex:menu.numberOfItems - 1];
    require([github.title isEqualToString:@"GitHub"], "GitHub menu label");
    require(github.enabled && github.target == controller &&
                github.action == @selector(openGitHub:),
            "GitHub menu action");
    Method openURL =
        class_getInstanceMethod(NSWorkspace.class, @selector(openURL:));
    require(openURL != nullptr, "NSWorkspace openURL: is available");
    IMP original = method_setImplementation(openURL, (IMP)captureOpenURL);
    [controller doCommandBySelector:github.action
                  commandDictionary:@{kIMKCommandMenuItemName : github}];
    method_setImplementation(openURL, original);
    require([openedURL.absoluteString
                isEqualToString:@"https://github.com/ph0ryn/beanKey"],
            "GitHub menu destination");
    require(menu.numberOfItems == 5,
            "Menu must contain the two model setup commands and the existing "
            "commands");
  }
}
