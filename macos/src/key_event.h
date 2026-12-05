#pragma once
#include "protocol.h"
#import <Cocoa/Cocoa.h>

namespace beankey::macos {
v2::KeyEvent keyEvent(NSEvent *event);
}
