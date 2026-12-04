#include "key_event.h"

#include <fcitx-utils/key.h>
#include <fcitx-utils/keysym.h>
#include <fcitx/event.h>

#include <cstdint>
#include <string>

#include "beankey.pb.h"

namespace beankey {
namespace {

std::string printableKeyText(fcitx::KeySym symbol) {
  const std::uint32_t codePoint = fcitx::Key::keySymToUnicode(symbol);
  if (codePoint < 0x20 || (codePoint >= 0x7f && codePoint <= 0x9f)) {
    return {};
  }
  return fcitx::Key::keySymToUTF8(symbol);
}

fcitx::KeySym controlSymbol(fcitx::KeySym symbol) {
  if (symbol >= FcitxKey_A && symbol <= FcitxKey_Z) {
    return static_cast<fcitx::KeySym>(symbol + (FcitxKey_a - FcitxKey_A));
  }
  return symbol;
}

v2::UserAction shortcutAction(fcitx::KeySym symbol) {
  switch (symbol) {
  case FcitxKey_h:
    return v2::USER_ACTION_BACKSPACE;
  case FcitxKey_p:
    return v2::USER_ACTION_UP;
  case FcitxKey_m:
    return v2::USER_ACTION_ENTER;
  case FcitxKey_n:
    return v2::USER_ACTION_DOWN;
  case FcitxKey_f:
    return v2::USER_ACTION_RIGHT;
  case FcitxKey_i:
    return v2::USER_ACTION_LEFT;
  case FcitxKey_o:
    return v2::USER_ACTION_RIGHT;
  case FcitxKey_l:
    return v2::USER_ACTION_FULL_WIDTH_ROMAN;
  case FcitxKey_j:
    return v2::USER_ACTION_HIRAGANA;
  case FcitxKey_k:
    return v2::USER_ACTION_KATAKANA;
  case FcitxKey_semicolon:
    return v2::USER_ACTION_HALF_WIDTH_KATAKANA;
  case FcitxKey_colon:
  case FcitxKey_apostrophe:
    return v2::USER_ACTION_HALF_WIDTH_ROMAN;
  default:
    return v2::USER_ACTION_UNSPECIFIED;
  }
}

v2::UserAction keyAction(const fcitx::KeyEvent &source) {
  const auto symbol = source.key().sym();
  const auto states = source.rawKey().states();
  if (states.test(fcitx::KeyState::Ctrl)) {
    // Desktop's Option fallthrough precedes its unknown-Control handling.
    if (states.test(fcitx::KeyState::Alt)) {
      return v2::USER_ACTION_UNSPECIFIED;
    }
    const auto logicalSymbol = controlSymbol(source.rawKey().sym());
    if (logicalSymbol == FcitxKey_Delete ||
        logicalSymbol == FcitxKey_BackSpace) {
      return v2::USER_ACTION_FORGET;
    }
    if (states.test(fcitx::KeyState::Shift)) {
      return logicalSymbol == FcitxKey_u ? v2::USER_ACTION_START_UNICODE_INPUT
                                        : v2::USER_ACTION_CONSUME;
    }
    const auto action = shortcutAction(logicalSymbol);
    return action == v2::USER_ACTION_UNSPECIFIED ? v2::USER_ACTION_CONSUME
                                                 : action;
  }
  switch (symbol) {
  case FcitxKey_BackSpace:
    return v2::USER_ACTION_BACKSPACE;
  case FcitxKey_Return:
  case FcitxKey_KP_Enter:
    return v2::USER_ACTION_ENTER;
  case FcitxKey_Escape:
    return v2::USER_ACTION_ESCAPE;
  case FcitxKey_space:
    return v2::USER_ACTION_SPACE;
  case FcitxKey_Tab:
  case FcitxKey_ISO_Left_Tab:
    return v2::USER_ACTION_TAB;
  case FcitxKey_Left:
    return v2::USER_ACTION_LEFT;
  case FcitxKey_Right:
    return v2::USER_ACTION_RIGHT;
  case FcitxKey_Up:
    return v2::USER_ACTION_UP;
  case FcitxKey_Down:
    return v2::USER_ACTION_DOWN;
  case FcitxKey_Eisu_toggle:
    return v2::USER_ACTION_EISU;
  case FcitxKey_Hiragana_Katakana:
  case FcitxKey_Kana_Lock:
    return v2::USER_ACTION_KANA;
  case FcitxKey_F6:
    return v2::USER_ACTION_HIRAGANA;
  case FcitxKey_F7:
    return v2::USER_ACTION_KATAKANA;
  case FcitxKey_F8:
    return v2::USER_ACTION_HALF_WIDTH_KATAKANA;
  case FcitxKey_F9:
    return v2::USER_ACTION_FULL_WIDTH_ROMAN;
  case FcitxKey_F10:
    return v2::USER_ACTION_HALF_WIDTH_ROMAN;
  default:
    return printableKeyText(symbol).empty() ? v2::USER_ACTION_UNSPECIFIED
                                            : v2::USER_ACTION_INPUT;
  }
}

} // namespace

void populateKeyEvent(const fcitx::KeyEvent &source, v2::KeyEvent *target) {
  const auto states = source.rawKey().states();
  const fcitx::KeyStates nonImeModifiers(
      {fcitx::KeyState::Super, fcitx::KeyState::Super2,
       fcitx::KeyState::Hyper, fcitx::KeyState::Meta});
  if (states.testAny(nonImeModifiers)) {
    target->set_action(v2::USER_ACTION_UNSPECIFIED);
    return;
  }
  target->set_action(keyAction(source));
  if (states.test(fcitx::KeyState::Shift)) {
    target->set_shift(true);
  }
  if (states.test(fcitx::KeyState::Ctrl) &&
      (target->action() == v2::USER_ACTION_LEFT ||
       target->action() == v2::USER_ACTION_RIGHT)) {
    const auto logicalSymbol = controlSymbol(source.rawKey().sym());
    if (logicalSymbol == FcitxKey_i || logicalSymbol == FcitxKey_o) {
      target->set_shift(true);
    }
  }
  const fcitx::KeyStates shortcutModifiers(
      {fcitx::KeyState::Ctrl, fcitx::KeyState::Alt});
  target->set_option(states.test(fcitx::KeyState::Alt) &&
                     !states.test(fcitx::KeyState::Ctrl));
  const std::string inputText = printableKeyText(source.key().sym());
  const std::string rawText = printableKeyText(source.rawKey().sym());
  // Raw symbols already include the layout's Shift result. Normalization may
  // uppercase Alt shortcuts; that is not generated text. Fcitx exposes no
  // separate Alt-stripped symbol for layouts where Alt itself produces a glyph.
  target->set_input(
      target->option() ? rawText : (inputText.empty() ? rawText : inputText));
  target->set_logical_text(rawText);
}

} // namespace beankey
