#pragma once
#include "client.h"
#import <Foundation/Foundation.h>

struct BKDaemonResult {
  std::optional<beankey::v2::Envelope> envelope;
  // False when the shared transport was dropped. Every session must reset;
  // true means only the calling session failed (a correlated protocol error).
  bool connectionAlive = true;
};

@interface BKDaemonConnection : NSObject
+ (NSString *)modelsDirectoryForHome:(NSString *)home;
+ (NSURL *)cliURLForBundle:(NSBundle *)bundle;
+ (instancetype)sharedConnection;
- (instancetype)initWithSocketPath:(NSString *)path
                          launcher:(BOOL (^)(void))launcher;
- (void)prepare;
- (BKDaemonResult)request:(const beankey::v2::Envelope &)request;
- (void)disconnect;
@property(nonatomic, readonly) BOOL ready;
@property(nonatomic, readonly) NSUInteger generation;
@end
