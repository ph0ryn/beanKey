#include "daemon_connection.h"
#include <memory>

@implementation BKDaemonConnection {
  std::shared_ptr<beankey::Client> _client;
  NSString *_socketPath;
  BOOL (^_launcher)(void);
  BOOL _preparing;
  NSUInteger _generation;
  NSUInteger _preparationAttempt;
  NSTimeInterval _retryAfter;
}
+ (NSString *)configurationPathForSupport:(NSString *)support {
  NSString *configPath =
      [support stringByAppendingPathComponent:@"config.toml"];
  BOOL isDirectory = NO;
  if (![[NSFileManager defaultManager] fileExistsAtPath:configPath
                                            isDirectory:&isDirectory] ||
      isDirectory ||
      ![[NSFileManager defaultManager] isReadableFileAtPath:configPath]) {
    NSLog(@"beanKey: configuration is not a readable file: %@", configPath);
    return nil;
  }
  return configPath;
}
+ (NSURL *)daemonURLForBundle:(NSBundle *)bundle {
  NSString *path = @BEANKEY_DAEMON_PATH;
  if (path.length)
    return [NSURL fileURLWithPath:path];
  return [bundle.resourceURL
      URLByAppendingPathComponent:@"beankey/bin/beankey-daemon"];
}
+ (instancetype)sharedConnection {
  static BKDaemonConnection *connection;
  static dispatch_once_t once;
  dispatch_once(&once, ^{
    NSString *runtime = [NSHomeDirectory()
        stringByAppendingPathComponent:@"Library/Caches/beanKey/runtime"];
    NSString *support = [NSHomeDirectory()
        stringByAppendingPathComponent:@"Library/Application Support/beanKey"];
    NSString *learning = [support stringByAppendingPathComponent:@"learning"];
    connection = [[self alloc]
        initWithSocketPath:
            [runtime stringByAppendingPathComponent:@"beankey/daemon.sock"]
                  launcher:^BOOL {
                    NSError *error = nil;
                    NSString *configPath = [BKDaemonConnection
                        configurationPathForSupport:support];
                    // A missing or unreadable configuration cannot be fixed by
                    // waiting for a daemon, so fail the launcher immediately.
                    if (!configPath)
                      return NO;
                    if (![[NSFileManager defaultManager]
                                  createDirectoryAtPath:runtime
                            withIntermediateDirectories:YES
                                             attributes:@{
                                               NSFilePosixPermissions : @0700
                                             }
                                                  error:&error]) {
                      NSLog(@"beanKey: cannot create runtime directory: %@",
                            error);
                      return NO;
                    }
                    NSTask *task = [[NSTask alloc] init];
                    task.executableURL = [BKDaemonConnection
                        daemonURLForBundle:NSBundle.mainBundle];
                    task.arguments = @[
                      @"--config", configPath, @"--runtime-root", runtime,
                      @"--learning-directory", learning
                    ];
                    NSString *logs = [NSHomeDirectory()
                        stringByAppendingPathComponent:@"Library/Logs/beanKey"];
                    if (![[NSFileManager defaultManager]
                                  createDirectoryAtPath:logs
                            withIntermediateDirectories:YES
                                             attributes:@{
                                               NSFilePosixPermissions : @0700
                                             }
                                                  error:&error]) {
                      NSLog(@"beanKey: cannot create log directory: %@", error);
                      return NO;
                    }
                    NSString *logPath =
                        [logs stringByAppendingPathComponent:@"daemon.log"];
                    if (![[NSFileManager defaultManager]
                            fileExistsAtPath:logPath] &&
                        ![[NSFileManager defaultManager]
                            createFileAtPath:logPath
                                    contents:nil
                                  attributes:@{
                                    NSFilePosixPermissions : @0600
                                  }]) {
                      NSLog(@"beanKey: cannot create daemon log");
                      return NO;
                    }
                    NSFileHandle *log =
                        [NSFileHandle fileHandleForWritingAtPath:logPath];
                    if (!log) {
                      NSLog(@"beanKey: cannot open daemon log");
                      return NO;
                    }
                    [log seekToEndOfFile];
                    task.standardOutput = log;
                    task.standardError = log;
                    if (![task launchAndReturnError:&error]) {
                      NSLog(@"beanKey: daemon launch failed: %@", error);
                      [log closeFile];
                      return NO;
                    }
                    [log closeFile];
                    return YES;
                  }];
  });
  return connection;
}
- (instancetype)initWithSocketPath:(NSString *)path
                          launcher:(BOOL (^)(void))launcher {
  self = [super init];
  if (self) {
    _socketPath = [path copy];
    _launcher = [launcher copy];
  }
  return self;
}
- (BOOL)ready {
  return _client && _client->connected();
}
- (NSUInteger)generation {
  return _generation;
}
- (void)prepare {
  NSAssert([NSThread isMainThread], @"IPC composition is main-thread confined");
  if (self.ready || _preparing)
    return;
  if ([NSDate timeIntervalSinceReferenceDate] < _retryAfter)
    return;
  _preparing = YES;
  const NSUInteger attempt = ++_preparationAttempt;
  const NSUInteger generation = _generation;
  const auto client = std::make_shared<beankey::Client>(_socketPath.UTF8String);
  BOOL (^launch)(void) = _launcher;
  dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
    const bool connected = client->ensureConnected(
        [launch] { return launch() ? true : false; }, std::chrono::seconds(30));
    dispatch_async(dispatch_get_main_queue(), ^{
      // A newer preparation attempt supersedes this one; never clear its flag.
      if (attempt != self->_preparationAttempt)
        return;
      self->_preparing = NO;
      if (generation != self->_generation)
        return;
      if (connected) {
        self->_client = client;
        self->_retryAfter = 0;
      } else {
        // Match the Fcitx addon's one-second retry backoff.
        self->_retryAfter = [NSDate timeIntervalSinceReferenceDate] + 1.0;
        NSLog(@"beanKey: daemon was not ready; retrying shortly");
      }
    });
  });
}
- (BKDaemonResult)request:(const beankey::v2::Envelope &)request {
  NSAssert([NSThread isMainThread], @"IPC requests are main-thread confined");
  BKDaemonResult result;
  if (!self.ready) {
    [self disconnect];
    result.connectionAlive = false;
    return result;
  }
  const auto response =
      _client->request(request, std::chrono::seconds(5));
  if (response.ok()) {
    result.envelope = response.envelope;
    return result;
  }
  if (response.kind == beankey::ClientErrorKind::Protocol &&
      !response.connectionLevel) {
    // Only the calling session is invalid; other windows keep using the
    // shared connection.
    return result;
  }
  [self disconnect];
  result.connectionAlive = false;
  return result;
}
- (void)disconnect {
  if (_client) {
    _client->disconnect();
    _client.reset();
  }
  ++_generation;
  // Invalidates any preparation still running against the old generation.
  ++_preparationAttempt;
  _preparing = NO;
  _retryAfter = 0;
}
@end
