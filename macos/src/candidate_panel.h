#pragma once
#include "beankey.pb.h"
#import <InputMethodKit/InputMethodKit.h>
#include <optional>

namespace beankey::macos {

// Tracks the visible slice and digit mappings without creating an AppKit window.
class CandidateWindow {
public:
  void update(const v2::StateResponse &state);
  int begin() const { return start_; }
  int end() const { return end_; }
  bool selecting() const { return selecting_; }
  std::optional<uint32_t> candidateForDigit(const v2::StateResponse &state,
                                            unsigned digit) const;

private:
  int start_ = 0;
  int end_ = 0;
  bool selecting_ = false;
};

} // namespace beankey::macos

@interface BKCandidatePanel : NSPanel
@property(nonatomic, copy) void (^selectCandidate)(uint32_t index);
@property(nonatomic, copy) void (^forgetCandidate)(uint32_t index);
@property(nonatomic, copy) void (^requestTypoCorrections)(void);
- (void)showState:(const beankey::v2::StateResponse &)state
           window:(const beankey::macos::CandidateWindow &)window
           client:(id<IMKTextInput>)client;
- (std::optional<uint32_t>)displayedCandidateAtRow:(NSUInteger)row;
- (void)reset;
@end
