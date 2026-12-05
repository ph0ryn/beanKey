#include "daemon_connection.h"
#include <cstdlib>
#include <iostream>
#include <unistd.h>

@interface BKDaemonConnection (ConfigPathTest)
+ (NSString *)configurationPathForHome:(NSString *)home;
+ (NSURL *)daemonURLForBundle:(NSBundle *)bundle;
@end

void require(bool value, const char *message) {
  if (!value) {
    std::cerr << message << '\n';
    std::exit(1);
  }
}

int main() {
  @autoreleasepool {
    char directory[] = "/tmp/beankey-config-test.XXXXXX";
    require(mkdtemp(directory) != nullptr,
            "Create temporary home directory");
    NSString *home = [[NSString stringWithUTF8String:directory]
        stringByResolvingSymlinksInPath];
    NSString *configured =
        [home stringByAppendingPathComponent:@".config/beankey/config.toml"];
    NSFileManager *files = [NSFileManager defaultManager];
    require([BKDaemonConnection configurationPathForHome:home] == nil,
            "Missing configuration fails before installation");
    require([files createDirectoryAtPath:[configured stringByDeletingLastPathComponent]
            withIntermediateDirectories:YES
                             attributes:nil
                                  error:nil],
            "Create the macOS configuration directory");
    require([@"default" writeToFile:configured
                        atomically:YES
                          encoding:NSUTF8StringEncoding
                           error:nil],
            "Create generated default configuration");
    require([[BKDaemonConnection configurationPathForHome:home]
                isEqualToString:configured],
            "Installed configuration is used");
    require([files removeItemAtPath:configured error:nil],
            "Remove user configuration");
    require(symlink("missing.toml", configured.fileSystemRepresentation) == 0,
            "Create dangling user configuration link");
    require([BKDaemonConnection configurationPathForHome:home] == nil,
            "Dangling user configuration fails instead of silently resetting");
    NSString *original =
        [home stringByAppendingPathComponent:@"beanKey.app"];
    NSString *contents = [original stringByAppendingPathComponent:@"Contents"];
    NSString *resources =
        [contents stringByAppendingPathComponent:@"Resources"];
    require([files createDirectoryAtPath:resources
            withIntermediateDirectories:YES
                             attributes:nil
                                  error:nil],
            "Create synthetic app resources");
    require([@{@"CFBundleIdentifier" : @"test.beankey.daemon-path",
               @"CFBundlePackageType" : @"APPL"}
                writeToFile:[contents stringByAppendingPathComponent:@"Info.plist"]
                 atomically:YES],
            "Create synthetic app metadata");
    NSBundle *originalBundle = [NSBundle bundleWithPath:original];
    require(originalBundle != nil, "Open synthetic app bundle");
    NSURL *originalURL = [BKDaemonConnection daemonURLForBundle:originalBundle];
    NSString *moved =
        [home stringByAppendingPathComponent:@"moved beanKey 日本語.app"];
    require([files moveItemAtPath:original toPath:moved error:nil],
            "Move synthetic app into a path with spaces and non-ASCII");
    NSString *daemonDirectory = [moved stringByAppendingPathComponent:
        @"Contents/Resources/beankey/bin"];
    require([files createDirectoryAtPath:daemonDirectory
            withIntermediateDirectories:YES
                             attributes:nil
                                  error:nil] &&
                [files createFileAtPath:[daemonDirectory
                    stringByAppendingPathComponent:@"beankey-daemon"]
                               contents:[NSData data]
                             attributes:nil],
            "Create bundled daemon after relocation");
    NSBundle *movedBundle = [NSBundle bundleWithPath:moved];
    require(movedBundle != nil, "Open moved synthetic app bundle");
    NSURL *movedURL = [BKDaemonConnection daemonURLForBundle:movedBundle];
    NSString *override = @BEANKEY_DAEMON_PATH;
    if (override.length) {
      require([originalURL.path isEqualToString:override] &&
                  [movedURL.path isEqualToString:override],
              "Explicit daemon path is unchanged by bundle relocation");
    } else {
      require([originalURL.path isEqualToString:
                  [original stringByAppendingPathComponent:
                      @"Contents/Resources/beankey/bin/beankey-daemon"]] &&
                  [movedURL.path isEqualToString:
                      [moved stringByAppendingPathComponent:
                          @"Contents/Resources/beankey/bin/beankey-daemon"]],
              "Daemon path follows relocated bundle resources without PATH lookup");
    }
    NSURL *originalCli = [BKDaemonConnection cliURLForBundle:originalBundle];
    NSURL *movedCli = [BKDaemonConnection cliURLForBundle:movedBundle];
    NSString *cliOverride = @BEANKEY_CLI_PATH;
    if (cliOverride.length) {
      require([originalCli.path isEqualToString:cliOverride] &&
                  [movedCli.path isEqualToString:cliOverride],
              "Explicit CLI path is unchanged by bundle relocation");
    } else {
      require([originalCli.path
                  isEqualToString:
                      [original stringByAppendingPathComponent:
                                    @"Contents/Resources/beankey/bin/beankey"]] &&
                  [movedCli.path
                      isEqualToString:
                          [moved stringByAppendingPathComponent:
                                     @"Contents/Resources/beankey/bin/beankey"]],
              "CLI path follows relocated bundle resources without PATH lookup");
    }
    require([[BKDaemonConnection modelsDirectoryForHome:home]
                isEqualToString:
                    [home stringByAppendingPathComponent:
                              @"Library/Application Support/beanKey/models"]],
            "Models directory uses the standard Application Support location");
    require([files removeItemAtPath:home error:nil],
            "Remove temporary home directory");
  }
}
