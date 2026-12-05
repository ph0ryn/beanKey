#pragma once

// Protobuf wire-format messages for ipc/beankey.proto.
//
// beankey.proto is the single source of truth for the protocol. This header
// mirrors that schema with plain C++20 types: no generated code and no
// libprotobuf runtime are involved. Each message keeps the same accessor names
// as protoc-generated C++ (set_*, mutable_*, has_*, *_case, add_*, clear_*,
// SerializeToString, ParseFromString, ...) so the frontends compile unchanged.
//
// Wire compatibility follows proto3:
//   * scalar defaults are not emitted,
//   * an explicitly present sub-message or oneof alternative is emitted even
//     when it is empty,
//   * parsing rejects malformed input instead of guessing.

#include <cstdint>
#include <string>
#include <utility>
#include <vector>

namespace beankey::v2 {

enum UserAction : int {
  USER_ACTION_UNSPECIFIED = 0,
  USER_ACTION_INPUT = 1,
  USER_ACTION_BACKSPACE = 2,
  USER_ACTION_ENTER = 3,
  USER_ACTION_ESCAPE = 4,
  USER_ACTION_SPACE = 5,
  USER_ACTION_TAB = 6,
  USER_ACTION_LEFT = 7,
  USER_ACTION_RIGHT = 8,
  USER_ACTION_UP = 9,
  USER_ACTION_DOWN = 10,
  USER_ACTION_FORGET = 11,
  USER_ACTION_HIRAGANA = 12,
  USER_ACTION_KATAKANA = 13,
  USER_ACTION_HALF_WIDTH_KATAKANA = 14,
  USER_ACTION_FULL_WIDTH_ROMAN = 15,
  USER_ACTION_HALF_WIDTH_ROMAN = 16,
  USER_ACTION_CONSUME = 17,
  USER_ACTION_START_UNICODE_INPUT = 18,
  USER_ACTION_EISU = 19,
  USER_ACTION_KANA = 20,
};

enum InputState : int {
  INPUT_STATE_UNSPECIFIED = 0,
  INPUT_STATE_NONE = 1,
  INPUT_STATE_COMPOSING = 2,
  INPUT_STATE_PREVIEWING = 3,
  INPUT_STATE_SELECTING = 4,
  INPUT_STATE_UNICODE = 5,
  INPUT_STATE_TYPO_CORRECTION = 6,
};

enum InputLanguage : int {
  INPUT_LANGUAGE_UNSPECIFIED = 0,
  INPUT_LANGUAGE_JAPANESE = 1,
  INPUT_LANGUAGE_ENGLISH = 2,
};

enum CandidateWindow : int {
  CANDIDATE_WINDOW_UNSPECIFIED = 0,
  CANDIDATE_WINDOW_HIDDEN = 1,
  CANDIDATE_WINDOW_PREVIEW = 2,
  CANDIDATE_WINDOW_SELECTING = 3,
  CANDIDATE_WINDOW_TYPO_CORRECTION = 4,
};

template <typename Derived> struct MessageBase {
  bool SerializeToString(std::string *output) const {
    std::string buffer;
    if (!static_cast<const Derived *>(this)->EncodeTo(buffer)) {
      return false;
    }
    output->swap(buffer);
    return true;
  }

  // Returns an empty string when the message holds a string field that is not
  // valid UTF-8, because proto3 strings must always be valid UTF-8.
  std::string SerializeAsString() const {
    std::string buffer;
    if (!static_cast<const Derived *>(this)->EncodeTo(buffer)) {
      return {};
    }
    return buffer;
  }

  bool ParseFromString(const std::string &data) {
    auto &message = *static_cast<Derived *>(this);
    message.Clear();
    const char *cursor = data.data();
    return message.DecodeFrom(cursor, data.data() + data.size(), 0);
  }

  bool ParseFromArray(const void *data, int size) {
    if (size < 0 || (data == nullptr && size != 0)) {
      return false;
    }
    auto &message = *static_cast<Derived *>(this);
    message.Clear();
    if (size == 0) {
      return true;
    }
    const char *cursor = static_cast<const char *>(data);
    return message.DecodeFrom(cursor, cursor + size, 0);
  }
};

struct SurroundingText : MessageBase<SurroundingText> {
  bool available() const { return available_; }
  void set_available(bool value) { available_ = value; }

  const std::string &text() const { return text_; }
  void set_text(std::string value) { text_ = std::move(value); }

  std::uint32_t cursor() const { return cursor_; }
  void set_cursor(std::uint32_t value) { cursor_ = value; }

  std::uint32_t anchor() const { return anchor_; }
  void set_anchor(std::uint32_t value) { anchor_ = value; }

  void Clear() { *this = SurroundingText{}; }
  void CopyFrom(const SurroundingText &other) { *this = other; }

  bool EncodeTo(std::string &output) const;
  bool DecodeFrom(const char *&cursor, const char *end, int depth);

private:
  bool available_ = false;
  std::string text_;
  std::uint32_t cursor_ = 0;
  std::uint32_t anchor_ = 0;
};

struct StartSession : MessageBase<StartSession> {
  bool has_surrounding_text() const { return surrounding_text_present_; }

  const SurroundingText &surrounding_text() const { return surrounding_text_; }
  SurroundingText *mutable_surrounding_text() {
    surrounding_text_present_ = true;
    return &surrounding_text_;
  }
  void clear_surrounding_text() {
    surrounding_text_present_ = false;
    surrounding_text_ = SurroundingText{};
  }

  void Clear() { *this = StartSession{}; }
  void CopyFrom(const StartSession &other) { *this = other; }

  bool EncodeTo(std::string &output) const;
  bool DecodeFrom(const char *&cursor, const char *end, int depth);

private:
  bool surrounding_text_present_ = false;
  SurroundingText surrounding_text_;
};

struct ResetSession : MessageBase<ResetSession> {
  void Clear() { *this = ResetSession{}; }
  void CopyFrom(const ResetSession &other) { *this = other; }

  bool EncodeTo(std::string &output) const;
  bool DecodeFrom(const char *&cursor, const char *end, int depth);
};

struct EndSession : MessageBase<EndSession> {
  bool commit_composition() const { return commit_composition_; }
  void set_commit_composition(bool value) { commit_composition_ = value; }

  void Clear() { *this = EndSession{}; }
  void CopyFrom(const EndSession &other) { *this = other; }

  bool EncodeTo(std::string &output) const;
  bool DecodeFrom(const char *&cursor, const char *end, int depth);

private:
  bool commit_composition_ = false;
};

struct KeyEvent : MessageBase<KeyEvent> {
  UserAction action() const { return action_; }
  void set_action(UserAction value) { action_ = value; }

  bool shift() const { return shift_; }
  void set_shift(bool value) { shift_ = value; }

  const std::string &input() const { return input_; }
  void set_input(std::string value) { input_ = std::move(value); }

  const std::string &logical_text() const { return logical_text_; }
  void set_logical_text(std::string value) { logical_text_ = std::move(value); }

  bool has_surrounding_text() const { return surrounding_text_present_; }

  const SurroundingText &surrounding_text() const { return surrounding_text_; }
  SurroundingText *mutable_surrounding_text() {
    surrounding_text_present_ = true;
    return &surrounding_text_;
  }
  void clear_surrounding_text() {
    surrounding_text_present_ = false;
    surrounding_text_ = SurroundingText{};
  }

  bool option() const { return option_; }
  void set_option(bool value) { option_ = value; }

  void Clear() { *this = KeyEvent{}; }
  void CopyFrom(const KeyEvent &other) { *this = other; }

  bool EncodeTo(std::string &output) const;
  bool DecodeFrom(const char *&cursor, const char *end, int depth);

private:
  UserAction action_ = USER_ACTION_UNSPECIFIED;
  bool shift_ = false;
  std::string input_;
  std::string logical_text_;
  bool surrounding_text_present_ = false;
  SurroundingText surrounding_text_;
  bool option_ = false;
};

struct SelectCandidate : MessageBase<SelectCandidate> {
  std::uint32_t index() const { return index_; }
  void set_index(std::uint32_t value) { index_ = value; }

  void Clear() { *this = SelectCandidate{}; }
  void CopyFrom(const SelectCandidate &other) { *this = other; }

  bool EncodeTo(std::string &output) const;
  bool DecodeFrom(const char *&cursor, const char *end, int depth);

private:
  std::uint32_t index_ = 0;
};

struct CommitComposition : MessageBase<CommitComposition> {
  void Clear() { *this = CommitComposition{}; }
  void CopyFrom(const CommitComposition &other) { *this = other; }

  bool EncodeTo(std::string &output) const;
  bool DecodeFrom(const char *&cursor, const char *end, int depth);
};

struct ForgetCandidate : MessageBase<ForgetCandidate> {
  std::uint32_t index() const { return index_; }
  void set_index(std::uint32_t value) { index_ = value; }

  void Clear() { *this = ForgetCandidate{}; }
  void CopyFrom(const ForgetCandidate &other) { *this = other; }

  bool EncodeTo(std::string &output) const;
  bool DecodeFrom(const char *&cursor, const char *end, int depth);

private:
  std::uint32_t index_ = 0;
};

struct ResetLearning : MessageBase<ResetLearning> {
  void Clear() { *this = ResetLearning{}; }
  void CopyFrom(const ResetLearning &other) { *this = other; }

  bool EncodeTo(std::string &output) const;
  bool DecodeFrom(const char *&cursor, const char *end, int depth);
};

struct RequestTypoCorrections : MessageBase<RequestTypoCorrections> {
  void Clear() { *this = RequestTypoCorrections{}; }
  void CopyFrom(const RequestTypoCorrections &other) { *this = other; }

  bool EncodeTo(std::string &output) const;
  bool DecodeFrom(const char *&cursor, const char *end, int depth);
};

struct Candidate : MessageBase<Candidate> {
  const std::string &text() const { return text_; }
  void set_text(std::string value) { text_ = std::move(value); }

  const std::string &annotation() const { return annotation_; }
  void set_annotation(std::string value) { annotation_ = std::move(value); }

  std::uint32_t index() const { return index_; }
  void set_index(std::uint32_t value) { index_ = value; }

  bool is_regular() const { return is_regular_; }
  void set_is_regular(bool value) { is_regular_ = value; }

  void Clear() { *this = Candidate{}; }
  void CopyFrom(const Candidate &other) { *this = other; }

  bool EncodeTo(std::string &output) const;
  bool DecodeFrom(const char *&cursor, const char *end, int depth);

private:
  std::string text_;
  std::string annotation_;
  std::uint32_t index_ = 0;
  bool is_regular_ = false;
};

struct Prediction : MessageBase<Prediction> {
  const std::string &display_text() const { return display_text_; }
  void set_display_text(std::string value) { display_text_ = std::move(value); }

  void Clear() { *this = Prediction{}; }
  void CopyFrom(const Prediction &other) { *this = other; }

  bool EncodeTo(std::string &output) const;
  bool DecodeFrom(const char *&cursor, const char *end, int depth);

private:
  std::string display_text_;
};

struct StateResponse : MessageBase<StateResponse> {
  bool consumed() const { return consumed_; }
  void set_consumed(bool value) { consumed_ = value; }

  const std::string &preedit() const { return preedit_; }
  void set_preedit(std::string value) { preedit_ = std::move(value); }

  std::uint32_t preedit_cursor() const { return preedit_cursor_; }
  void set_preedit_cursor(std::uint32_t value) { preedit_cursor_ = value; }

  int candidates_size() const {
    return static_cast<int>(candidates_.size());
  }
  const std::vector<Candidate> &candidates() const { return candidates_; }
  const Candidate &candidates(int index) const {
    return candidates_[static_cast<std::size_t>(index)];
  }
  Candidate *add_candidates() {
    candidates_.emplace_back();
    return &candidates_.back();
  }
  void clear_candidates() { candidates_.clear(); }

  std::int32_t selected_candidate() const { return selected_candidate_; }
  void set_selected_candidate(std::int32_t value) {
    selected_candidate_ = value;
  }

  const std::string &commit() const { return commit_; }
  void set_commit(std::string value) { commit_ = std::move(value); }

  bool reset() const { return reset_; }
  void set_reset(bool value) { reset_ = value; }

  bool lm_typo_available() const { return lm_typo_available_; }
  void set_lm_typo_available(bool value) { lm_typo_available_ = value; }

  bool learning_available() const { return learning_available_; }
  void set_learning_available(bool value) { learning_available_ = value; }

  bool learning_writable() const { return learning_writable_; }
  void set_learning_writable(bool value) { learning_writable_ = value; }

  InputState input_state() const { return input_state_; }
  void set_input_state(InputState value) { input_state_ = value; }

  CandidateWindow candidate_window() const { return candidate_window_; }
  void set_candidate_window(CandidateWindow value) {
    candidate_window_ = value;
  }

  std::uint32_t highlighted_preedit_length() const {
    return highlighted_preedit_length_;
  }
  void set_highlighted_preedit_length(std::uint32_t value) {
    highlighted_preedit_length_ = value;
  }

  bool has_prediction() const { return prediction_present_; }
  const Prediction &prediction() const { return prediction_; }
  Prediction *mutable_prediction() {
    prediction_present_ = true;
    return &prediction_;
  }
  void clear_prediction() {
    prediction_present_ = false;
    prediction_ = Prediction{};
  }

  InputLanguage input_language() const { return input_language_; }
  void set_input_language(InputLanguage value) { input_language_ = value; }

  void Clear() { *this = StateResponse{}; }
  void CopyFrom(const StateResponse &other) { *this = other; }

  bool EncodeTo(std::string &output) const;
  bool DecodeFrom(const char *&cursor, const char *end, int depth);

private:
  bool consumed_ = false;
  std::string preedit_;
  std::uint32_t preedit_cursor_ = 0;
  std::vector<Candidate> candidates_;
  std::int32_t selected_candidate_ = 0;
  std::string commit_;
  bool reset_ = false;
  bool lm_typo_available_ = false;
  bool learning_available_ = false;
  bool learning_writable_ = false;
  InputState input_state_ = INPUT_STATE_UNSPECIFIED;
  CandidateWindow candidate_window_ = CANDIDATE_WINDOW_UNSPECIFIED;
  std::uint32_t highlighted_preedit_length_ = 0;
  bool prediction_present_ = false;
  Prediction prediction_;
  InputLanguage input_language_ = INPUT_LANGUAGE_UNSPECIFIED;
};

struct ProtocolError : MessageBase<ProtocolError> {
  enum Code : int {
    CODE_UNSPECIFIED = 0,
    CODE_UNSUPPORTED_VERSION = 1,
    CODE_INVALID_PAYLOAD = 2,
    CODE_MESSAGE_TOO_LARGE = 3,
    CODE_UNKNOWN_SESSION = 4,
    CODE_OUT_OF_ORDER_REQUEST = 5,
    CODE_INTERNAL = 6,
  };

  Code code() const { return code_; }
  void set_code(Code value) { code_ = value; }

  const std::string &message() const { return message_; }
  void set_message(std::string value) { message_ = std::move(value); }

  void Clear() { *this = ProtocolError{}; }
  void CopyFrom(const ProtocolError &other) { *this = other; }

  bool EncodeTo(std::string &output) const;
  bool DecodeFrom(const char *&cursor, const char *end, int depth);

private:
  Code code_ = CODE_UNSPECIFIED;
  std::string message_;
};

struct Request : MessageBase<Request> {
  enum PayloadCase : int {
    PAYLOAD_NOT_SET = 0,
    kStartSession = 10,
    kResetSession = 11,
    kEndSession = 12,
    kKeyEvent = 13,
    kSelectCandidate = 14,
    kCommitComposition = 15,
    kForgetCandidate = 16,
    kResetLearning = 17,
    kRequestTypoCorrections = 18,
  };

  PayloadCase payload_case() const { return payload_case_; }
  void clear_payload() { *this = Request{}; }

  bool has_start_session() const { return payload_case_ == kStartSession; }
  const StartSession &start_session() const { return start_session_; }
  StartSession *mutable_start_session();
  void clear_start_session() {
    if (payload_case_ == kStartSession) {
      clear_payload();
    }
  }

  bool has_reset_session() const { return payload_case_ == kResetSession; }
  const ResetSession &reset_session() const { return reset_session_; }
  ResetSession *mutable_reset_session();
  void clear_reset_session() {
    if (payload_case_ == kResetSession) {
      clear_payload();
    }
  }

  bool has_end_session() const { return payload_case_ == kEndSession; }
  const EndSession &end_session() const { return end_session_; }
  EndSession *mutable_end_session();
  void clear_end_session() {
    if (payload_case_ == kEndSession) {
      clear_payload();
    }
  }

  bool has_key_event() const { return payload_case_ == kKeyEvent; }
  const KeyEvent &key_event() const { return key_event_; }
  KeyEvent *mutable_key_event();
  void clear_key_event() {
    if (payload_case_ == kKeyEvent) {
      clear_payload();
    }
  }

  bool has_select_candidate() const {
    return payload_case_ == kSelectCandidate;
  }
  const SelectCandidate &select_candidate() const { return select_candidate_; }
  SelectCandidate *mutable_select_candidate();
  void clear_select_candidate() {
    if (payload_case_ == kSelectCandidate) {
      clear_payload();
    }
  }

  bool has_commit_composition() const {
    return payload_case_ == kCommitComposition;
  }
  const CommitComposition &commit_composition() const {
    return commit_composition_;
  }
  CommitComposition *mutable_commit_composition();
  void clear_commit_composition() {
    if (payload_case_ == kCommitComposition) {
      clear_payload();
    }
  }

  bool has_forget_candidate() const {
    return payload_case_ == kForgetCandidate;
  }
  const ForgetCandidate &forget_candidate() const { return forget_candidate_; }
  ForgetCandidate *mutable_forget_candidate();
  void clear_forget_candidate() {
    if (payload_case_ == kForgetCandidate) {
      clear_payload();
    }
  }

  bool has_reset_learning() const { return payload_case_ == kResetLearning; }
  const ResetLearning &reset_learning() const { return reset_learning_; }
  ResetLearning *mutable_reset_learning();
  void clear_reset_learning() {
    if (payload_case_ == kResetLearning) {
      clear_payload();
    }
  }

  bool has_request_typo_corrections() const {
    return payload_case_ == kRequestTypoCorrections;
  }
  const RequestTypoCorrections &request_typo_corrections() const {
    return request_typo_corrections_;
  }
  RequestTypoCorrections *mutable_request_typo_corrections();
  void clear_request_typo_corrections() {
    if (payload_case_ == kRequestTypoCorrections) {
      clear_payload();
    }
  }

  void Clear() { *this = Request{}; }
  void CopyFrom(const Request &other) { *this = other; }

  bool EncodeTo(std::string &output) const;
  bool DecodeFrom(const char *&cursor, const char *end, int depth);

private:
  PayloadCase payload_case_ = PAYLOAD_NOT_SET;
  StartSession start_session_;
  ResetSession reset_session_;
  EndSession end_session_;
  KeyEvent key_event_;
  SelectCandidate select_candidate_;
  CommitComposition commit_composition_;
  ForgetCandidate forget_candidate_;
  ResetLearning reset_learning_;
  RequestTypoCorrections request_typo_corrections_;
};

struct Response : MessageBase<Response> {
  enum PayloadCase : int {
    PAYLOAD_NOT_SET = 0,
    kStateResponse = 20,
    kProtocolError = 21,
  };

  PayloadCase payload_case() const { return payload_case_; }
  void clear_payload() { *this = Response{}; }

  bool has_state_response() const { return payload_case_ == kStateResponse; }
  const StateResponse &state_response() const { return state_response_; }
  StateResponse *mutable_state_response();
  void clear_state_response() {
    if (payload_case_ == kStateResponse) {
      clear_payload();
    }
  }

  bool has_protocol_error() const { return payload_case_ == kProtocolError; }
  const ProtocolError &protocol_error() const { return protocol_error_; }
  ProtocolError *mutable_protocol_error();
  void clear_protocol_error() {
    if (payload_case_ == kProtocolError) {
      clear_payload();
    }
  }

  void Clear() { *this = Response{}; }
  void CopyFrom(const Response &other) { *this = other; }

  bool EncodeTo(std::string &output) const;
  bool DecodeFrom(const char *&cursor, const char *end, int depth);

private:
  PayloadCase payload_case_ = PAYLOAD_NOT_SET;
  StateResponse state_response_;
  ProtocolError protocol_error_;
};

struct Envelope : MessageBase<Envelope> {
  enum BodyCase : int {
    BODY_NOT_SET = 0,
    kRequest = 10,
    kResponse = 11,
  };

  std::uint32_t protocol_version() const { return protocol_version_; }
  void set_protocol_version(std::uint32_t value) {
    protocol_version_ = value;
  }

  std::uint64_t request_id() const { return request_id_; }
  void set_request_id(std::uint64_t value) { request_id_ = value; }

  const std::string &session_id() const { return session_id_; }
  void set_session_id(std::string value) { session_id_ = std::move(value); }

  BodyCase body_case() const { return body_case_; }
  void clear_body() {
    body_case_ = BODY_NOT_SET;
    request_ = Request{};
    response_ = Response{};
  }

  bool has_request() const { return body_case_ == kRequest; }
  const Request &request() const { return request_; }
  Request *mutable_request();
  void clear_request() {
    if (body_case_ == kRequest) {
      clear_body();
    }
  }

  bool has_response() const { return body_case_ == kResponse; }
  const Response &response() const { return response_; }
  Response *mutable_response();
  void clear_response() {
    if (body_case_ == kResponse) {
      clear_body();
    }
  }

  void Clear() { *this = Envelope{}; }
  void CopyFrom(const Envelope &other) { *this = other; }

  bool EncodeTo(std::string &output) const;
  bool DecodeFrom(const char *&cursor, const char *end, int depth);

private:
  std::uint32_t protocol_version_ = 0;
  std::uint64_t request_id_ = 0;
  std::string session_id_;
  BodyCase body_case_ = BODY_NOT_SET;
  Request request_;
  Response response_;
};

// Oneof mutators reset the alternative only when the active case changes, which
// matches protoc's mutable_*() semantics.
inline StartSession *Request::mutable_start_session() {
  if (payload_case_ != kStartSession) {
    start_session_ = StartSession{};
    payload_case_ = kStartSession;
  }
  return &start_session_;
}

inline ResetSession *Request::mutable_reset_session() {
  if (payload_case_ != kResetSession) {
    reset_session_ = ResetSession{};
    payload_case_ = kResetSession;
  }
  return &reset_session_;
}

inline EndSession *Request::mutable_end_session() {
  if (payload_case_ != kEndSession) {
    end_session_ = EndSession{};
    payload_case_ = kEndSession;
  }
  return &end_session_;
}

inline KeyEvent *Request::mutable_key_event() {
  if (payload_case_ != kKeyEvent) {
    key_event_ = KeyEvent{};
    payload_case_ = kKeyEvent;
  }
  return &key_event_;
}

inline SelectCandidate *Request::mutable_select_candidate() {
  if (payload_case_ != kSelectCandidate) {
    select_candidate_ = SelectCandidate{};
    payload_case_ = kSelectCandidate;
  }
  return &select_candidate_;
}

inline CommitComposition *Request::mutable_commit_composition() {
  if (payload_case_ != kCommitComposition) {
    commit_composition_ = CommitComposition{};
    payload_case_ = kCommitComposition;
  }
  return &commit_composition_;
}

inline ForgetCandidate *Request::mutable_forget_candidate() {
  if (payload_case_ != kForgetCandidate) {
    forget_candidate_ = ForgetCandidate{};
    payload_case_ = kForgetCandidate;
  }
  return &forget_candidate_;
}

inline ResetLearning *Request::mutable_reset_learning() {
  if (payload_case_ != kResetLearning) {
    reset_learning_ = ResetLearning{};
    payload_case_ = kResetLearning;
  }
  return &reset_learning_;
}

inline RequestTypoCorrections *Request::mutable_request_typo_corrections() {
  if (payload_case_ != kRequestTypoCorrections) {
    request_typo_corrections_ = RequestTypoCorrections{};
    payload_case_ = kRequestTypoCorrections;
  }
  return &request_typo_corrections_;
}

inline StateResponse *Response::mutable_state_response() {
  if (payload_case_ != kStateResponse) {
    state_response_ = StateResponse{};
    payload_case_ = kStateResponse;
  }
  return &state_response_;
}

inline ProtocolError *Response::mutable_protocol_error() {
  if (payload_case_ != kProtocolError) {
    protocol_error_ = ProtocolError{};
    payload_case_ = kProtocolError;
  }
  return &protocol_error_;
}

inline Request *Envelope::mutable_request() {
  if (body_case_ != kRequest) {
    request_ = Request{};
    body_case_ = kRequest;
  }
  return &request_;
}

inline Response *Envelope::mutable_response() {
  if (body_case_ != kResponse) {
    response_ = Response{};
    body_case_ = kResponse;
  }
  return &response_;
}

} // namespace beankey::v2
