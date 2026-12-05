#pragma once
#include "daemon_connection.h"
#import <InputMethodKit/InputMethodKit.h>

@class BKCandidatePanel;

@interface BKInputSession : NSObject
- (instancetype)initWithConnection:(BKDaemonConnection *)connection;
// A nil panel keeps candidate selection available without a WindowServer.
- (instancetype)initWithConnection:(BKDaemonConnection *)connection
                    candidatePanel:(BKCandidatePanel *)panel;
- (void)activate;
- (BOOL)handleEvent:(NSEvent *)event client:(id<IMKTextInput>)client;
- (BOOL)selectCandidate:(uint32_t)index;
- (void)forgetCandidate:(uint32_t)index;
- (void)commit:(id<IMKTextInput>)client;
- (void)deactivate:(id<IMKTextInput>)client;
// Starts the daemon session without querying a text client when the transport
// is ready, so the menu can reflect learning availability before the first key.
- (void)refreshLearningAvailability;
- (void)resetLearning;
@property(nonatomic, readonly) BOOL learningAvailable;
@end
