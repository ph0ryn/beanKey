#pragma once

namespace fcitx {
class KeyEvent;
}

namespace beankey {
namespace v2 {
class KeyEvent;
}

void populateKeyEvent(const fcitx::KeyEvent &source, v2::KeyEvent *target);

} // namespace beankey
