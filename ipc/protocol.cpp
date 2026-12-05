// Protobuf wire-format codec for ipc/beankey.proto.
//
// The encoder only emits non-default proto3 scalars, explicit sub-messages and
// the active oneof alternative. The decoder validates tags, varints, nesting
// depth and UTF-8, and rejects malformed payloads instead of skipping them.

#include "protocol.h"

#include <cstddef>
#include <cstdint>
#include <string>
#include <string_view>
#include <utility>

namespace beankey::v2 {
namespace {

constexpr int kMaximumNestingDepth = 64;
constexpr std::uint32_t kMaximumFieldNumber = (1U << 29U) - 1U;

enum class WireType : std::uint32_t {
  kVarint = 0,
  kFixed64 = 1,
  kLengthDelimited = 2,
  kFixed32 = 5,
};

// Rejects overlong encodings, surrogate code points and code points above
// U+10FFFF, which is exactly what proto3 strings guarantee.
bool IsValidUtf8(std::string_view text) {
  std::size_t index = 0;
  while (index < text.size()) {
    const auto lead = static_cast<std::uint8_t>(text[index]);
    if (lead < 0x80U) {
      ++index;
      continue;
    }
    int continuationCount = 0;
    std::uint32_t codePoint = 0;
    std::uint32_t minimum = 0;
    if ((lead & 0xe0U) == 0xc0U) {
      continuationCount = 1;
      codePoint = lead & 0x1fU;
      minimum = 0x80U;
    } else if ((lead & 0xf0U) == 0xe0U) {
      continuationCount = 2;
      codePoint = lead & 0x0fU;
      minimum = 0x800U;
    } else if ((lead & 0xf8U) == 0xf0U) {
      continuationCount = 3;
      codePoint = lead & 0x07U;
      minimum = 0x10000U;
    } else {
      return false;
    }
    if (index + static_cast<std::size_t>(continuationCount) >= text.size()) {
      return false;
    }
    for (int offset = 1; offset <= continuationCount; ++offset) {
      const auto byte = static_cast<std::uint8_t>(text[index + offset]);
      if ((byte & 0xc0U) != 0x80U) {
        return false;
      }
      codePoint = (codePoint << 6U) | (byte & 0x3fU);
    }
    if (codePoint < minimum || codePoint > 0x10ffffU ||
        (codePoint >= 0xd800U && codePoint <= 0xdfffU)) {
      return false;
    }
    index += static_cast<std::size_t>(continuationCount) + 1;
  }
  return true;
}

void AppendVarint(std::string &output, std::uint64_t value) {
  while (value >= 0x80U) {
    output.push_back(static_cast<char>((value & 0x7fU) | 0x80U));
    value >>= 7U;
  }
  output.push_back(static_cast<char>(value));
}

void AppendTag(std::string &output, std::uint32_t field, WireType type) {
  AppendVarint(output, (static_cast<std::uint64_t>(field) << 3U) |
                           static_cast<std::uint64_t>(type));
}

void AppendVarintField(std::string &output, std::uint32_t field,
                       std::uint64_t value) {
  if (value == 0) {
    return;
  }
  AppendTag(output, field, WireType::kVarint);
  AppendVarint(output, value);
}

void AppendBoolField(std::string &output, std::uint32_t field, bool value) {
  AppendVarintField(output, field, value ? 1U : 0U);
}

void AppendEnumField(std::string &output, std::uint32_t field, int value) {
  if (value == 0) {
    return;
  }
  AppendTag(output, field, WireType::kVarint);
  AppendVarint(output,
               static_cast<std::uint64_t>(static_cast<std::int64_t>(value)));
}

void AppendSInt32Field(std::string &output, std::uint32_t field,
                       std::int32_t value) {
  if (value == 0) {
    return;
  }
  const auto zigzag = static_cast<std::uint32_t>(
      (static_cast<std::uint32_t>(value) << 1U) ^
      static_cast<std::uint32_t>(value >> 31));
  AppendTag(output, field, WireType::kVarint);
  AppendVarint(output, zigzag);
}

bool AppendStringField(std::string &output, std::uint32_t field,
                       const std::string &value) {
  if (value.empty()) {
    return true;
  }
  if (!IsValidUtf8(value)) {
    return false;
  }
  AppendTag(output, field, WireType::kLengthDelimited);
  AppendVarint(output, value.size());
  output.append(value);
  return true;
}

template <typename Message>
bool AppendMessageField(std::string &output, std::uint32_t field,
                        const Message &message) {
  std::string encoded;
  if (!message.EncodeTo(encoded)) {
    return false;
  }
  AppendTag(output, field, WireType::kLengthDelimited);
  AppendVarint(output, encoded.size());
  output.append(encoded);
  return true;
}

bool SkipBytes(const char *&cursor, const char *end, std::uint64_t size) {
  if (size > static_cast<std::uint64_t>(end - cursor)) {
    return false;
  }
  cursor += static_cast<std::ptrdiff_t>(size);
  return true;
}

bool ReadVarint(const char *&cursor, const char *end, std::uint64_t &value) {
  value = 0;
  for (unsigned int index = 0; index < 10; ++index) {
    if (cursor == end) {
      return false;
    }
    const auto byte = static_cast<std::uint8_t>(*cursor++);
    // The tenth byte may only carry the single remaining bit of a 64-bit value.
    if (index == 9 && (byte & 0xfeU) != 0) {
      return false;
    }
    value |= static_cast<std::uint64_t>(byte & 0x7fU) << (7U * index);
    if ((byte & 0x80U) == 0) {
      return true;
    }
  }
  return false;
}

bool ReadTag(const char *&cursor, const char *end, std::uint32_t &field,
             WireType &type) {
  std::uint64_t tag = 0;
  if (!ReadVarint(cursor, end, tag) || tag > 0xffffffffULL) {
    return false;
  }
  field = static_cast<std::uint32_t>(tag >> 3U);
  if (field == 0 || field > kMaximumFieldNumber) {
    return false;
  }
  switch (tag & 0x7U) {
  case 0:
    type = WireType::kVarint;
    return true;
  case 1:
    type = WireType::kFixed64;
    return true;
  case 2:
    type = WireType::kLengthDelimited;
    return true;
  case 5:
    type = WireType::kFixed32;
    return true;
  default:
    return false;
  }
}

bool SkipField(const char *&cursor, const char *end, WireType type) {
  switch (type) {
  case WireType::kVarint: {
    std::uint64_t value = 0;
    return ReadVarint(cursor, end, value);
  }
  case WireType::kFixed64:
    return SkipBytes(cursor, end, 8);
  case WireType::kLengthDelimited: {
    std::uint64_t size = 0;
    if (!ReadVarint(cursor, end, size)) {
      return false;
    }
    return SkipBytes(cursor, end, size);
  }
  case WireType::kFixed32:
    return SkipBytes(cursor, end, 4);
  }
  return false;
}

bool ReadSubmessage(const char *&cursor, const char *end, WireType type,
                    const char *&payloadEnd) {
  if (type != WireType::kLengthDelimited) {
    return false;
  }
  std::uint64_t size = 0;
  if (!ReadVarint(cursor, end, size) ||
      size > static_cast<std::uint64_t>(end - cursor)) {
    return false;
  }
  payloadEnd = cursor + static_cast<std::size_t>(size);
  return true;
}

bool SkipRemainingFields(const char *&cursor, const char *end) {
  while (cursor != end) {
    std::uint32_t field = 0;
    WireType type = WireType::kVarint;
    if (!ReadTag(cursor, end, field, type) ||
        !SkipField(cursor, end, type)) {
      return false;
    }
  }
  return true;
}

template <typename Message>
bool DecodeMessageField(const char *&cursor, const char *end, WireType type,
                        Message &message, int depth,
                        bool (*decode)(const char *&, const char *, Message &,
                                       int)) {
  const char *payloadEnd = nullptr;
  if (!ReadSubmessage(cursor, end, type, payloadEnd)) {
    return false;
  }
  message.Clear();
  return decode(cursor, payloadEnd, message, depth + 1);
}

bool DecodeBool(const char *&cursor, const char *end, WireType type,
                bool &value) {
  if (type != WireType::kVarint) {
    return false;
  }
  std::uint64_t raw = 0;
  if (!ReadVarint(cursor, end, raw)) {
    return false;
  }
  value = raw != 0;
  return true;
}

bool DecodeUInt32(const char *&cursor, const char *end, WireType type,
                  std::uint32_t &value) {
  if (type != WireType::kVarint) {
    return false;
  }
  std::uint64_t raw = 0;
  if (!ReadVarint(cursor, end, raw) || raw > 0xffffffffULL) {
    return false;
  }
  value = static_cast<std::uint32_t>(raw);
  return true;
}

bool DecodeUInt64(const char *&cursor, const char *end, WireType type,
                  std::uint64_t &value) {
  return type == WireType::kVarint && ReadVarint(cursor, end, value);
}

bool DecodeSInt32(const char *&cursor, const char *end, WireType type,
                  std::int32_t &value) {
  if (type != WireType::kVarint) {
    return false;
  }
  std::uint64_t raw = 0;
  if (!ReadVarint(cursor, end, raw) || raw > 0xffffffffULL) {
    return false;
  }
  const auto zigzag = static_cast<std::uint32_t>(raw);
  value = static_cast<std::int32_t>((zigzag >> 1U) ^ (0U - (zigzag & 1U)));
  return true;
}

bool DecodeEnum(const char *&cursor, const char *end, WireType type,
                int &value) {
  if (type != WireType::kVarint) {
    return false;
  }
  std::uint64_t raw = 0;
  if (!ReadVarint(cursor, end, raw) || raw > 0xffffffffULL) {
    return false;
  }
  value = static_cast<std::int32_t>(static_cast<std::uint32_t>(raw));
  return true;
}

bool DecodeString(const char *&cursor, const char *end, WireType type,
                  std::string &value) {
  if (type != WireType::kLengthDelimited) {
    return false;
  }
  std::uint64_t size = 0;
  if (!ReadVarint(cursor, end, size) ||
      size > static_cast<std::uint64_t>(end - cursor)) {
    return false;
  }
  const auto length = static_cast<std::size_t>(size);
  value.assign(cursor, length);
  cursor += length;
  return IsValidUtf8(value);
}

bool DecodeSurroundingText(const char *&cursor, const char *end,
                           SurroundingText &message, int depth) {
  if (depth > kMaximumNestingDepth) {
    return false;
  }
  while (cursor != end) {
    std::uint32_t field = 0;
    WireType type = WireType::kVarint;
    if (!ReadTag(cursor, end, field, type)) {
      return false;
    }
    switch (field) {
    case 1: {
      bool value = false;
      if (!DecodeBool(cursor, end, type, value)) {
        return false;
      }
      message.set_available(value);
      break;
    }
    case 2: {
      std::string value;
      if (!DecodeString(cursor, end, type, value)) {
        return false;
      }
      message.set_text(std::move(value));
      break;
    }
    case 3: {
      std::uint32_t value = 0;
      if (!DecodeUInt32(cursor, end, type, value)) {
        return false;
      }
      message.set_cursor(value);
      break;
    }
    case 4: {
      std::uint32_t value = 0;
      if (!DecodeUInt32(cursor, end, type, value)) {
        return false;
      }
      message.set_anchor(value);
      break;
    }
    default:
      if (!SkipField(cursor, end, type)) {
        return false;
      }
      break;
    }
  }
  return true;
}

bool DecodeStartSession(const char *&cursor, const char *end,
                        StartSession &message, int depth) {
  if (depth > kMaximumNestingDepth) {
    return false;
  }
  while (cursor != end) {
    std::uint32_t field = 0;
    WireType type = WireType::kVarint;
    if (!ReadTag(cursor, end, field, type)) {
      return false;
    }
    if (field == 1) {
      if (!DecodeMessageField(cursor, end, type,
                              *message.mutable_surrounding_text(), depth,
                              DecodeSurroundingText)) {
        return false;
      }
    } else if (!SkipField(cursor, end, type)) {
      return false;
    }
  }
  return true;
}

bool DecodeResetSession(const char *&cursor, const char *end,
                        ResetSession & /*message*/, int depth) {
  return depth <= kMaximumNestingDepth && SkipRemainingFields(cursor, end);
}

bool DecodeEndSession(const char *&cursor, const char *end, EndSession &message,
                      int depth) {
  if (depth > kMaximumNestingDepth) {
    return false;
  }
  while (cursor != end) {
    std::uint32_t field = 0;
    WireType type = WireType::kVarint;
    if (!ReadTag(cursor, end, field, type)) {
      return false;
    }
    if (field == 1) {
      bool value = false;
      if (!DecodeBool(cursor, end, type, value)) {
        return false;
      }
      message.set_commit_composition(value);
    } else if (!SkipField(cursor, end, type)) {
      return false;
    }
  }
  return true;
}

bool DecodeKeyEvent(const char *&cursor, const char *end, KeyEvent &message,
                    int depth) {
  if (depth > kMaximumNestingDepth) {
    return false;
  }
  while (cursor != end) {
    std::uint32_t field = 0;
    WireType type = WireType::kVarint;
    if (!ReadTag(cursor, end, field, type)) {
      return false;
    }
    switch (field) {
    case 1: {
      int value = 0;
      if (!DecodeEnum(cursor, end, type, value)) {
        return false;
      }
      message.set_action(static_cast<UserAction>(value));
      break;
    }
    case 2: {
      bool value = false;
      if (!DecodeBool(cursor, end, type, value)) {
        return false;
      }
      message.set_shift(value);
      break;
    }
    case 3: {
      std::string value;
      if (!DecodeString(cursor, end, type, value)) {
        return false;
      }
      message.set_input(std::move(value));
      break;
    }
    case 4: {
      std::string value;
      if (!DecodeString(cursor, end, type, value)) {
        return false;
      }
      message.set_logical_text(std::move(value));
      break;
    }
    case 5: {
      if (!DecodeMessageField(cursor, end, type,
                              *message.mutable_surrounding_text(), depth,
                              DecodeSurroundingText)) {
        return false;
      }
      break;
    }
    case 6: {
      bool value = false;
      if (!DecodeBool(cursor, end, type, value)) {
        return false;
      }
      message.set_option(value);
      break;
    }
    default:
      if (!SkipField(cursor, end, type)) {
        return false;
      }
      break;
    }
  }
  return true;
}

bool DecodeSelectCandidate(const char *&cursor, const char *end,
                           SelectCandidate &message, int depth) {
  if (depth > kMaximumNestingDepth) {
    return false;
  }
  while (cursor != end) {
    std::uint32_t field = 0;
    WireType type = WireType::kVarint;
    if (!ReadTag(cursor, end, field, type)) {
      return false;
    }
    if (field == 1) {
      std::uint32_t value = 0;
      if (!DecodeUInt32(cursor, end, type, value)) {
        return false;
      }
      message.set_index(value);
    } else if (!SkipField(cursor, end, type)) {
      return false;
    }
  }
  return true;
}

bool DecodeCommitComposition(const char *&cursor, const char *end,
                             CommitComposition & /*message*/, int depth) {
  return depth <= kMaximumNestingDepth && SkipRemainingFields(cursor, end);
}

bool DecodeForgetCandidate(const char *&cursor, const char *end,
                           ForgetCandidate &message, int depth) {
  if (depth > kMaximumNestingDepth) {
    return false;
  }
  while (cursor != end) {
    std::uint32_t field = 0;
    WireType type = WireType::kVarint;
    if (!ReadTag(cursor, end, field, type)) {
      return false;
    }
    if (field == 1) {
      std::uint32_t value = 0;
      if (!DecodeUInt32(cursor, end, type, value)) {
        return false;
      }
      message.set_index(value);
    } else if (!SkipField(cursor, end, type)) {
      return false;
    }
  }
  return true;
}

bool DecodeResetLearning(const char *&cursor, const char *end,
                         ResetLearning & /*message*/, int depth) {
  return depth <= kMaximumNestingDepth && SkipRemainingFields(cursor, end);
}

bool DecodeRequestTypoCorrections(const char *&cursor, const char *end,
                                  RequestTypoCorrections & /*message*/,
                                  int depth) {
  return depth <= kMaximumNestingDepth && SkipRemainingFields(cursor, end);
}

bool DecodeCandidate(const char *&cursor, const char *end, Candidate &message,
                     int depth) {
  if (depth > kMaximumNestingDepth) {
    return false;
  }
  while (cursor != end) {
    std::uint32_t field = 0;
    WireType type = WireType::kVarint;
    if (!ReadTag(cursor, end, field, type)) {
      return false;
    }
    switch (field) {
    case 1: {
      std::string value;
      if (!DecodeString(cursor, end, type, value)) {
        return false;
      }
      message.set_text(std::move(value));
      break;
    }
    case 2: {
      std::string value;
      if (!DecodeString(cursor, end, type, value)) {
        return false;
      }
      message.set_annotation(std::move(value));
      break;
    }
    case 3: {
      std::uint32_t value = 0;
      if (!DecodeUInt32(cursor, end, type, value)) {
        return false;
      }
      message.set_index(value);
      break;
    }
    case 4: {
      bool value = false;
      if (!DecodeBool(cursor, end, type, value)) {
        return false;
      }
      message.set_is_regular(value);
      break;
    }
    default:
      if (!SkipField(cursor, end, type)) {
        return false;
      }
      break;
    }
  }
  return true;
}

bool DecodePrediction(const char *&cursor, const char *end,
                      Prediction &message, int depth) {
  if (depth > kMaximumNestingDepth) {
    return false;
  }
  while (cursor != end) {
    std::uint32_t field = 0;
    WireType type = WireType::kVarint;
    if (!ReadTag(cursor, end, field, type)) {
      return false;
    }
    if (field == 1) {
      std::string value;
      if (!DecodeString(cursor, end, type, value)) {
        return false;
      }
      message.set_display_text(std::move(value));
    } else if (!SkipField(cursor, end, type)) {
      return false;
    }
  }
  return true;
}

bool DecodeStateResponse(const char *&cursor, const char *end,
                         StateResponse &message, int depth) {
  if (depth > kMaximumNestingDepth) {
    return false;
  }
  while (cursor != end) {
    std::uint32_t field = 0;
    WireType type = WireType::kVarint;
    if (!ReadTag(cursor, end, field, type)) {
      return false;
    }
    switch (field) {
    case 1: {
      bool value = false;
      if (!DecodeBool(cursor, end, type, value)) {
        return false;
      }
      message.set_consumed(value);
      break;
    }
    case 2: {
      std::string value;
      if (!DecodeString(cursor, end, type, value)) {
        return false;
      }
      message.set_preedit(std::move(value));
      break;
    }
    case 3: {
      std::uint32_t value = 0;
      if (!DecodeUInt32(cursor, end, type, value)) {
        return false;
      }
      message.set_preedit_cursor(value);
      break;
    }
    case 4: {
      Candidate &candidate = *message.add_candidates();
      if (!DecodeMessageField(cursor, end, type, candidate, depth,
                              DecodeCandidate)) {
        return false;
      }
      break;
    }
    case 5: {
      std::int32_t value = 0;
      if (!DecodeSInt32(cursor, end, type, value)) {
        return false;
      }
      message.set_selected_candidate(value);
      break;
    }
    case 6: {
      std::string value;
      if (!DecodeString(cursor, end, type, value)) {
        return false;
      }
      message.set_commit(std::move(value));
      break;
    }
    case 7: {
      bool value = false;
      if (!DecodeBool(cursor, end, type, value)) {
        return false;
      }
      message.set_reset(value);
      break;
    }
    case 8: {
      bool value = false;
      if (!DecodeBool(cursor, end, type, value)) {
        return false;
      }
      message.set_lm_typo_available(value);
      break;
    }
    case 9: {
      bool value = false;
      if (!DecodeBool(cursor, end, type, value)) {
        return false;
      }
      message.set_learning_available(value);
      break;
    }
    case 10: {
      bool value = false;
      if (!DecodeBool(cursor, end, type, value)) {
        return false;
      }
      message.set_learning_writable(value);
      break;
    }
    case 11: {
      int value = 0;
      if (!DecodeEnum(cursor, end, type, value)) {
        return false;
      }
      message.set_input_state(static_cast<InputState>(value));
      break;
    }
    case 12: {
      int value = 0;
      if (!DecodeEnum(cursor, end, type, value)) {
        return false;
      }
      message.set_candidate_window(static_cast<CandidateWindow>(value));
      break;
    }
    case 13: {
      std::uint32_t value = 0;
      if (!DecodeUInt32(cursor, end, type, value)) {
        return false;
      }
      message.set_highlighted_preedit_length(value);
      break;
    }
    case 14: {
      if (!DecodeMessageField(cursor, end, type,
                              *message.mutable_prediction(), depth,
                              DecodePrediction)) {
        return false;
      }
      break;
    }
    case 15: {
      int value = 0;
      if (!DecodeEnum(cursor, end, type, value)) {
        return false;
      }
      message.set_input_language(static_cast<InputLanguage>(value));
      break;
    }
    default:
      if (!SkipField(cursor, end, type)) {
        return false;
      }
      break;
    }
  }
  return true;
}

bool DecodeProtocolError(const char *&cursor, const char *end,
                         ProtocolError &message, int depth) {
  if (depth > kMaximumNestingDepth) {
    return false;
  }
  while (cursor != end) {
    std::uint32_t field = 0;
    WireType type = WireType::kVarint;
    if (!ReadTag(cursor, end, field, type)) {
      return false;
    }
    switch (field) {
    case 1: {
      int value = 0;
      if (!DecodeEnum(cursor, end, type, value)) {
        return false;
      }
      message.set_code(static_cast<ProtocolError::Code>(value));
      break;
    }
    case 2: {
      std::string value;
      if (!DecodeString(cursor, end, type, value)) {
        return false;
      }
      message.set_message(std::move(value));
      break;
    }
    default:
      if (!SkipField(cursor, end, type)) {
        return false;
      }
      break;
    }
  }
  return true;
}

bool DecodeRequest(const char *&cursor, const char *end, Request &message,
                   int depth) {
  if (depth > kMaximumNestingDepth) {
    return false;
  }
  while (cursor != end) {
    std::uint32_t field = 0;
    WireType type = WireType::kVarint;
    if (!ReadTag(cursor, end, field, type)) {
      return false;
    }
    switch (field) {
    case 10:
      message.clear_payload();
      if (!DecodeMessageField(cursor, end, type,
                              *message.mutable_start_session(), depth,
                              DecodeStartSession)) {
        return false;
      }
      break;
    case 11:
      message.clear_payload();
      if (!DecodeMessageField(cursor, end, type,
                              *message.mutable_reset_session(), depth,
                              DecodeResetSession)) {
        return false;
      }
      break;
    case 12:
      message.clear_payload();
      if (!DecodeMessageField(cursor, end, type,
                              *message.mutable_end_session(), depth,
                              DecodeEndSession)) {
        return false;
      }
      break;
    case 13:
      message.clear_payload();
      if (!DecodeMessageField(cursor, end, type,
                              *message.mutable_key_event(), depth,
                              DecodeKeyEvent)) {
        return false;
      }
      break;
    case 14:
      message.clear_payload();
      if (!DecodeMessageField(cursor, end, type,
                              *message.mutable_select_candidate(), depth,
                              DecodeSelectCandidate)) {
        return false;
      }
      break;
    case 15:
      message.clear_payload();
      if (!DecodeMessageField(cursor, end, type,
                              *message.mutable_commit_composition(), depth,
                              DecodeCommitComposition)) {
        return false;
      }
      break;
    case 16:
      message.clear_payload();
      if (!DecodeMessageField(cursor, end, type,
                              *message.mutable_forget_candidate(), depth,
                              DecodeForgetCandidate)) {
        return false;
      }
      break;
    case 17:
      message.clear_payload();
      if (!DecodeMessageField(cursor, end, type,
                              *message.mutable_reset_learning(), depth,
                              DecodeResetLearning)) {
        return false;
      }
      break;
    case 18:
      message.clear_payload();
      if (!DecodeMessageField(cursor, end, type,
                              *message.mutable_request_typo_corrections(),
                              depth, DecodeRequestTypoCorrections)) {
        return false;
      }
      break;
    default:
      if (!SkipField(cursor, end, type)) {
        return false;
      }
      break;
    }
  }
  return true;
}

bool DecodeResponse(const char *&cursor, const char *end, Response &message,
                    int depth) {
  if (depth > kMaximumNestingDepth) {
    return false;
  }
  while (cursor != end) {
    std::uint32_t field = 0;
    WireType type = WireType::kVarint;
    if (!ReadTag(cursor, end, field, type)) {
      return false;
    }
    switch (field) {
    case 20:
      message.clear_payload();
      if (!DecodeMessageField(cursor, end, type,
                              *message.mutable_state_response(), depth,
                              DecodeStateResponse)) {
        return false;
      }
      break;
    case 21:
      message.clear_payload();
      if (!DecodeMessageField(cursor, end, type,
                              *message.mutable_protocol_error(), depth,
                              DecodeProtocolError)) {
        return false;
      }
      break;
    default:
      if (!SkipField(cursor, end, type)) {
        return false;
      }
      break;
    }
  }
  return true;
}

bool DecodeEnvelope(const char *&cursor, const char *end, Envelope &message,
                    int depth) {
  if (depth > kMaximumNestingDepth) {
    return false;
  }
  while (cursor != end) {
    std::uint32_t field = 0;
    WireType type = WireType::kVarint;
    if (!ReadTag(cursor, end, field, type)) {
      return false;
    }
    switch (field) {
    case 1: {
      std::uint32_t value = 0;
      if (!DecodeUInt32(cursor, end, type, value)) {
        return false;
      }
      message.set_protocol_version(value);
      break;
    }
    case 2: {
      std::uint64_t value = 0;
      if (!DecodeUInt64(cursor, end, type, value)) {
        return false;
      }
      message.set_request_id(value);
      break;
    }
    case 3: {
      std::string value;
      if (!DecodeString(cursor, end, type, value)) {
        return false;
      }
      message.set_session_id(std::move(value));
      break;
    }
    case 10:
      message.clear_body();
      if (!DecodeMessageField(cursor, end, type,
                              *message.mutable_request(), depth,
                              DecodeRequest)) {
        return false;
      }
      break;
    case 11:
      message.clear_body();
      if (!DecodeMessageField(cursor, end, type,
                              *message.mutable_response(), depth,
                              DecodeResponse)) {
        return false;
      }
      break;
    default:
      if (!SkipField(cursor, end, type)) {
        return false;
      }
      break;
    }
  }
  return true;
}

} // namespace

bool SurroundingText::EncodeTo(std::string &output) const {
  AppendBoolField(output, 1, available_);
  if (!AppendStringField(output, 2, text_)) {
    return false;
  }
  AppendVarintField(output, 3, cursor_);
  AppendVarintField(output, 4, anchor_);
  return true;
}

bool SurroundingText::DecodeFrom(const char *&cursor, const char *end,
                                 int depth) {
  return DecodeSurroundingText(cursor, end, *this, depth);
}

bool StartSession::EncodeTo(std::string &output) const {
  return !surrounding_text_present_ ||
         AppendMessageField(output, 1, surrounding_text_);
}

bool StartSession::DecodeFrom(const char *&cursor, const char *end,
                              int depth) {
  return DecodeStartSession(cursor, end, *this, depth);
}

bool ResetSession::EncodeTo(std::string & /*output*/) const { return true; }

bool ResetSession::DecodeFrom(const char *&cursor, const char *end,
                              int depth) {
  return DecodeResetSession(cursor, end, *this, depth);
}

bool EndSession::EncodeTo(std::string &output) const {
  AppendBoolField(output, 1, commit_composition_);
  return true;
}

bool EndSession::DecodeFrom(const char *&cursor, const char *end, int depth) {
  return DecodeEndSession(cursor, end, *this, depth);
}

bool KeyEvent::EncodeTo(std::string &output) const {
  AppendEnumField(output, 1, static_cast<int>(action_));
  AppendBoolField(output, 2, shift_);
  if (!AppendStringField(output, 3, input_)) {
    return false;
  }
  if (!AppendStringField(output, 4, logical_text_)) {
    return false;
  }
  if (surrounding_text_present_ &&
      !AppendMessageField(output, 5, surrounding_text_)) {
    return false;
  }
  AppendBoolField(output, 6, option_);
  return true;
}

bool KeyEvent::DecodeFrom(const char *&cursor, const char *end, int depth) {
  return DecodeKeyEvent(cursor, end, *this, depth);
}

bool SelectCandidate::EncodeTo(std::string &output) const {
  AppendVarintField(output, 1, index_);
  return true;
}

bool SelectCandidate::DecodeFrom(const char *&cursor, const char *end,
                                 int depth) {
  return DecodeSelectCandidate(cursor, end, *this, depth);
}

bool CommitComposition::EncodeTo(std::string & /*output*/) const {
  return true;
}

bool CommitComposition::DecodeFrom(const char *&cursor, const char *end,
                                   int depth) {
  return DecodeCommitComposition(cursor, end, *this, depth);
}

bool ForgetCandidate::EncodeTo(std::string &output) const {
  AppendVarintField(output, 1, index_);
  return true;
}

bool ForgetCandidate::DecodeFrom(const char *&cursor, const char *end,
                                 int depth) {
  return DecodeForgetCandidate(cursor, end, *this, depth);
}

bool ResetLearning::EncodeTo(std::string & /*output*/) const { return true; }

bool ResetLearning::DecodeFrom(const char *&cursor, const char *end,
                               int depth) {
  return DecodeResetLearning(cursor, end, *this, depth);
}

bool RequestTypoCorrections::EncodeTo(std::string & /*output*/) const {
  return true;
}

bool RequestTypoCorrections::DecodeFrom(const char *&cursor, const char *end,
                                        int depth) {
  return DecodeRequestTypoCorrections(cursor, end, *this, depth);
}

bool Candidate::EncodeTo(std::string &output) const {
  if (!AppendStringField(output, 1, text_)) {
    return false;
  }
  if (!AppendStringField(output, 2, annotation_)) {
    return false;
  }
  AppendVarintField(output, 3, index_);
  AppendBoolField(output, 4, is_regular_);
  return true;
}

bool Candidate::DecodeFrom(const char *&cursor, const char *end, int depth) {
  return DecodeCandidate(cursor, end, *this, depth);
}

bool Prediction::EncodeTo(std::string &output) const {
  return AppendStringField(output, 1, display_text_);
}

bool Prediction::DecodeFrom(const char *&cursor, const char *end, int depth) {
  return DecodePrediction(cursor, end, *this, depth);
}

bool StateResponse::EncodeTo(std::string &output) const {
  AppendBoolField(output, 1, consumed_);
  if (!AppendStringField(output, 2, preedit_)) {
    return false;
  }
  AppendVarintField(output, 3, preedit_cursor_);
  for (const auto &candidate : candidates_) {
    if (!AppendMessageField(output, 4, candidate)) {
      return false;
    }
  }
  AppendSInt32Field(output, 5, selected_candidate_);
  if (!AppendStringField(output, 6, commit_)) {
    return false;
  }
  AppendBoolField(output, 7, reset_);
  AppendBoolField(output, 8, lm_typo_available_);
  AppendBoolField(output, 9, learning_available_);
  AppendBoolField(output, 10, learning_writable_);
  AppendEnumField(output, 11, static_cast<int>(input_state_));
  AppendEnumField(output, 12, static_cast<int>(candidate_window_));
  AppendVarintField(output, 13, highlighted_preedit_length_);
  if (prediction_present_ && !AppendMessageField(output, 14, prediction_)) {
    return false;
  }
  AppendEnumField(output, 15, static_cast<int>(input_language_));
  return true;
}

bool StateResponse::DecodeFrom(const char *&cursor, const char *end,
                               int depth) {
  return DecodeStateResponse(cursor, end, *this, depth);
}

bool ProtocolError::EncodeTo(std::string &output) const {
  AppendEnumField(output, 1, static_cast<int>(code_));
  return AppendStringField(output, 2, message_);
}

bool ProtocolError::DecodeFrom(const char *&cursor, const char *end,
                               int depth) {
  return DecodeProtocolError(cursor, end, *this, depth);
}

bool Request::EncodeTo(std::string &output) const {
  switch (payload_case_) {
  case kStartSession:
    return AppendMessageField(output, 10, start_session_);
  case kResetSession:
    return AppendMessageField(output, 11, reset_session_);
  case kEndSession:
    return AppendMessageField(output, 12, end_session_);
  case kKeyEvent:
    return AppendMessageField(output, 13, key_event_);
  case kSelectCandidate:
    return AppendMessageField(output, 14, select_candidate_);
  case kCommitComposition:
    return AppendMessageField(output, 15, commit_composition_);
  case kForgetCandidate:
    return AppendMessageField(output, 16, forget_candidate_);
  case kResetLearning:
    return AppendMessageField(output, 17, reset_learning_);
  case kRequestTypoCorrections:
    return AppendMessageField(output, 18, request_typo_corrections_);
  case PAYLOAD_NOT_SET:
    return true;
  }
  return true;
}

bool Request::DecodeFrom(const char *&cursor, const char *end, int depth) {
  return DecodeRequest(cursor, end, *this, depth);
}

bool Response::EncodeTo(std::string &output) const {
  switch (payload_case_) {
  case kStateResponse:
    return AppendMessageField(output, 20, state_response_);
  case kProtocolError:
    return AppendMessageField(output, 21, protocol_error_);
  case PAYLOAD_NOT_SET:
    return true;
  }
  return true;
}

bool Response::DecodeFrom(const char *&cursor, const char *end, int depth) {
  return DecodeResponse(cursor, end, *this, depth);
}

bool Envelope::EncodeTo(std::string &output) const {
  AppendVarintField(output, 1, protocol_version_);
  AppendVarintField(output, 2, request_id_);
  if (!AppendStringField(output, 3, session_id_)) {
    return false;
  }
  switch (body_case_) {
  case kRequest:
    return AppendMessageField(output, 10, request_);
  case kResponse:
    return AppendMessageField(output, 11, response_);
  case BODY_NOT_SET:
    return true;
  }
  return true;
}

bool Envelope::DecodeFrom(const char *&cursor, const char *end, int depth) {
  return DecodeEnvelope(cursor, end, *this, depth);
}

} // namespace beankey::v2
