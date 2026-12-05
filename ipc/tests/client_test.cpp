#include "client.h"

#include <fcntl.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

#include <array>
#ifdef NDEBUG
#undef NDEBUG
#endif
#include <cassert>
#include <cerrno>
#include <chrono>
#include <cstdint>
#include <cstring>
#include <limits>
#include <string>
#include <thread>

namespace {

using beankey::Client;
using beankey::ClientErrorKind;
using beankey::ClientResponse;

int closeOnExec(int descriptor) {
  if (descriptor < 0) {
    return -1;
  }
  const int flags = fcntl(descriptor, F_GETFD);
  if (flags < 0 || fcntl(descriptor, F_SETFD, flags | FD_CLOEXEC) < 0) {
    const int error = errno;
    close(descriptor);
    errno = error;
    return -1;
  }
  return descriptor;
}

int createListenerSocket() {
  return closeOnExec(socket(AF_UNIX, SOCK_STREAM, 0));
}

int acceptConnection(int listener) {
  return closeOnExec(accept(listener, nullptr, nullptr));
}

bool readAll(int socket, void *data, std::size_t size) {
  auto *current = static_cast<std::uint8_t *>(data);
  while (size > 0) {
    const auto count = read(socket, current, size);
    if (count <= 0) {
      return false;
    }
    current += count;
    size -= static_cast<std::size_t>(count);
  }
  return true;
}

bool writeAll(int socket, const void *data, std::size_t size) {
  const auto *current = static_cast<const std::uint8_t *>(data);
  while (size > 0) {
    const auto count = write(socket, current, size);
    if (count <= 0) {
      return false;
    }
    current += count;
    size -= static_cast<std::size_t>(count);
  }
  return true;
}

std::string readFrame(int socket) {
  std::uint32_t size = 0;
  for (unsigned int index = 0; index < 5; ++index) {
    std::uint8_t byte = 0;
    assert(readAll(socket, &byte, 1));
    size |= static_cast<std::uint32_t>(byte & 0x7fU) << (index * 7U);
    if ((byte & 0x80U) == 0) {
      std::string payload(size, '\0');
      assert(readAll(socket, payload.data(), payload.size()));
      return payload;
    }
  }
  return {};
}

void writeLength(int socket, std::uint32_t size) {
  std::array<std::uint8_t, 5> prefix{};
  std::size_t count = 0;
  do {
    auto byte = static_cast<std::uint8_t>(size & 0x7fU);
    size >>= 7U;
    if (size != 0) {
      byte |= 0x80U;
    }
    prefix[count++] = byte;
  } while (size != 0);
  assert(writeAll(socket, prefix.data(), count));
}

void writeFrame(int socket, const std::string &payload) {
  writeLength(socket, static_cast<std::uint32_t>(payload.size()));
  assert(writeAll(socket, payload.data(), payload.size()));
}

beankey::v2::Envelope makeRequest(std::uint64_t requestId,
                                  const std::string &sessionId) {
  beankey::v2::Envelope request;
  request.set_protocol_version(Client::kProtocolVersion);
  request.set_request_id(requestId);
  request.set_session_id(sessionId);
  request.mutable_request()->mutable_reset_session();
  return request;
}

beankey::v2::Envelope makeStateResponse(const beankey::v2::Envelope &request) {
  beankey::v2::Envelope response;
  response.set_protocol_version(request.protocol_version());
  response.set_request_id(request.request_id());
  response.set_session_id(request.session_id());
  auto *state = response.mutable_response()->mutable_state_response();
  state->set_consumed(true);
  state->set_preedit("かな");
  return response;
}

std::string varintBytes(std::uint64_t value) {
  std::string bytes;
  while (value >= 0x80U) {
    bytes.push_back(static_cast<char>((value & 0x7fU) | 0x80U));
    value >>= 7U;
  }
  bytes.push_back(static_cast<char>(value));
  return bytes;
}

std::string tagBytes(std::uint32_t field, std::uint32_t wireType) {
  return varintBytes((static_cast<std::uint64_t>(field) << 3U) | wireType);
}

void testCodecRoundTrip() {
  beankey::v2::Envelope request;
  request.set_protocol_version(2);
  request.set_request_id(std::uint64_t{1} << 40U);
  request.set_session_id("session-かな");
  auto *key = request.mutable_request()->mutable_key_event();
  key->set_action(beankey::v2::USER_ACTION_KATAKANA);
  key->set_shift(true);
  key->set_input("a");
  key->set_logical_text("A");
  key->set_option(true);
  auto *surrounding = key->mutable_surrounding_text();
  surrounding->set_available(true);
  surrounding->set_text("前後");
  surrounding->set_cursor(1);
  surrounding->set_anchor(0);

  std::string payload;
  assert(request.SerializeToString(&payload));
  assert(!payload.empty());
  beankey::v2::Envelope parsedRequest;
  assert(parsedRequest.ParseFromString(payload));
  assert(parsedRequest.protocol_version() == 2);
  assert(parsedRequest.request_id() == (std::uint64_t{1} << 40U));
  assert(parsedRequest.session_id() == "session-かな");
  assert(parsedRequest.body_case() == beankey::v2::Envelope::kRequest);
  assert(parsedRequest.request().payload_case() ==
         beankey::v2::Request::kKeyEvent);
  const auto &parsedKey = parsedRequest.request().key_event();
  assert(parsedKey.action() == beankey::v2::USER_ACTION_KATAKANA);
  assert(parsedKey.shift());
  assert(parsedKey.input() == "a");
  assert(parsedKey.logical_text() == "A");
  assert(parsedKey.option());
  assert(parsedKey.has_surrounding_text());
  assert(parsedKey.surrounding_text().available());
  assert(parsedKey.surrounding_text().text() == "前後");
  assert(parsedKey.surrounding_text().cursor() == 1);
  assert(parsedKey.surrounding_text().anchor() == 0);

  beankey::v2::Envelope response;
  response.set_protocol_version(2);
  response.set_request_id(std::uint64_t{1} << 40U);
  response.set_session_id("session-かな");
  auto *state = response.mutable_response()->mutable_state_response();
  state->set_consumed(true);
  state->set_preedit("かな");
  state->set_preedit_cursor(2);
  state->set_selected_candidate(-2);
  state->set_commit("漢字");
  state->set_reset(true);
  state->set_lm_typo_available(true);
  state->set_learning_available(true);
  state->set_learning_writable(true);
  state->set_input_state(beankey::v2::INPUT_STATE_SELECTING);
  state->set_candidate_window(beankey::v2::CANDIDATE_WINDOW_SELECTING);
  state->set_highlighted_preedit_length(1);
  state->set_input_language(beankey::v2::INPUT_LANGUAGE_JAPANESE);
  auto *first = state->add_candidates();
  first->set_text("漢字");
  first->set_annotation("noun");
  first->set_index(1);
  first->set_is_regular(true);
  auto *second = state->add_candidates();
  second->set_text("感じ");
  second->set_annotation("");
  second->set_index(2);
  second->set_is_regular(false);
  state->mutable_prediction()->set_display_text("予測");

  assert(response.SerializeToString(&payload));
  beankey::v2::Envelope parsedResponse;
  assert(parsedResponse.ParseFromString(payload));
  assert(parsedResponse.body_case() == beankey::v2::Envelope::kResponse);
  assert(parsedResponse.response().payload_case() ==
         beankey::v2::Response::kStateResponse);
  const auto &parsedState = parsedResponse.response().state_response();
  assert(parsedState.consumed());
  assert(parsedState.preedit() == "かな");
  assert(parsedState.preedit_cursor() == 2);
  assert(parsedState.selected_candidate() == -2);
  assert(parsedState.commit() == "漢字");
  assert(parsedState.reset());
  assert(parsedState.lm_typo_available());
  assert(parsedState.learning_available());
  assert(parsedState.learning_writable());
  assert(parsedState.input_state() == beankey::v2::INPUT_STATE_SELECTING);
  assert(parsedState.candidate_window() ==
         beankey::v2::CANDIDATE_WINDOW_SELECTING);
  assert(parsedState.highlighted_preedit_length() == 1);
  assert(parsedState.input_language() ==
         beankey::v2::INPUT_LANGUAGE_JAPANESE);
  assert(parsedState.candidates_size() == 2);
  assert(parsedState.candidates().size() == 2);
  assert(parsedState.candidates(0).text() == "漢字");
  assert(parsedState.candidates(0).annotation() == "noun");
  assert(parsedState.candidates(0).index() == 1);
  assert(parsedState.candidates(0).is_regular());
  assert(parsedState.candidates(1).text() == "感じ");
  assert(parsedState.candidates(1).index() == 2);
  assert(!parsedState.candidates(1).is_regular());
  assert(parsedState.has_prediction());
  assert(parsedState.prediction().display_text() == "予測");

  beankey::v2::ProtocolError error;
  error.set_code(beankey::v2::ProtocolError::CODE_MESSAGE_TOO_LARGE);
  error.set_message("too large");
  assert(error.SerializeToString(&payload));
  beankey::v2::ProtocolError parsedError;
  assert(parsedError.ParseFromString(payload));
  assert(parsedError.code() ==
         beankey::v2::ProtocolError::CODE_MESSAGE_TOO_LARGE);
  assert(parsedError.message() == "too large");
}

void testCodecSInt32() {
  const std::array<std::int32_t, 7> values{
      std::numeric_limits<std::int32_t>::min(), -100, -1, 0,
      1, 100, std::numeric_limits<std::int32_t>::max()};
  for (const auto value : values) {
    beankey::v2::StateResponse response;
    response.set_selected_candidate(value);
    std::string payload;
    assert(response.SerializeToString(&payload));
    beankey::v2::StateResponse parsed;
    assert(parsed.ParseFromString(payload));
    assert(parsed.selected_candidate() == value);
  }

  // ZigZag maps -1 to 1, so field 5 is emitted as a one-byte varint.
  beankey::v2::StateResponse negative;
  negative.set_selected_candidate(-1);
  assert(negative.SerializeAsString() == std::string("\x28\x01", 2));
  beankey::v2::StateResponse zero;
  zero.set_selected_candidate(0);
  assert(zero.SerializeAsString().empty());
}

void testCodecOneof() {
  beankey::v2::Envelope envelope;
  envelope.mutable_request()->mutable_reset_session();
  assert(envelope.body_case() == beankey::v2::Envelope::kRequest);
  assert(envelope.has_request());
  envelope.mutable_response()->mutable_state_response();
  assert(envelope.body_case() == beankey::v2::Envelope::kResponse);
  assert(!envelope.has_request());
  envelope.clear_response();
  assert(envelope.body_case() == beankey::v2::Envelope::BODY_NOT_SET);

  beankey::v2::Request request;
  request.mutable_key_event()->set_input("a");
  request.mutable_select_candidate()->set_index(3);
  assert(request.payload_case() == beankey::v2::Request::kSelectCandidate);
  assert(request.select_candidate().index() == 3);
  // Switching back resets the previous alternative instead of reviving it.
  request.mutable_key_event();
  assert(request.payload_case() == beankey::v2::Request::kKeyEvent);
  assert(request.key_event().input().empty());

  // A oneof sub-message is emitted even though it carries no fields.
  beankey::v2::Envelope emptyPayload;
  emptyPayload.mutable_request()->mutable_reset_session();
  assert(emptyPayload.SerializeAsString() ==
         std::string("\x52\x02\x5a\x00", 4));
  beankey::v2::Envelope parsed;
  assert(parsed.ParseFromString(emptyPayload.SerializeAsString()));
  assert(parsed.request().payload_case() ==
         beankey::v2::Request::kResetSession);
}

void testCodecRepeatedCandidates() {
  beankey::v2::StateResponse state;
  for (std::uint32_t index = 0; index < 3; ++index) {
    auto *candidate = state.add_candidates();
    candidate->set_index(index);
    candidate->set_text("候補" + std::to_string(index));
    candidate->set_is_regular(index != 1);
  }
  std::string payload;
  assert(state.SerializeToString(&payload));
  beankey::v2::StateResponse parsed;
  assert(parsed.ParseFromString(payload));
  assert(parsed.candidates_size() == 3);
  for (std::uint32_t index = 0; index < 3; ++index) {
    assert(parsed.candidates(static_cast<int>(index)).index() == index);
    assert(parsed.candidates(static_cast<int>(index)).text() ==
           "候補" + std::to_string(index));
  }
  parsed.clear_candidates();
  assert(parsed.candidates_size() == 0);
  assert(parsed.candidates().empty());
}

void testCodecUtf8() {
  beankey::v2::StateResponse valid;
  valid.set_preedit("あいう");
  std::string payload;
  assert(valid.SerializeToString(&payload));
  beankey::v2::StateResponse parsedValid;
  assert(parsedValid.ParseFromString(payload));
  assert(parsedValid.preedit() == "あいう");

  const std::array<std::string, 3> invalid{
      std::string("\xff", 1), std::string("\xc0\xaf", 2),
      std::string("\xed\xa0\x80", 3)};
  for (const auto &bytes : invalid) {
    beankey::v2::StateResponse message;
    message.set_preedit(bytes);
    payload.clear();
    assert(!message.SerializeToString(&payload));
    assert(message.SerializeAsString().empty());

    // Field 2 (preedit), length-delimited with the malformed bytes.
    std::string malformed = tagBytes(2, 2) + varintBytes(bytes.size()) + bytes;
    beankey::v2::StateResponse parsedInvalid;
    assert(!parsedInvalid.ParseFromString(malformed));
  }
}

void testCodecUnknownFields() {
  beankey::v2::Envelope envelope;
  envelope.set_protocol_version(2);
  envelope.set_request_id(300);
  envelope.set_session_id("ab");
  envelope.mutable_request()->mutable_reset_session();
  std::string payload = envelope.SerializeAsString();
  payload += tagBytes(100, 0) + varintBytes(7);
  payload += tagBytes(101, 1) + std::string(8, '\x01');
  payload += tagBytes(102, 2) + varintBytes(3) + std::string("abc");
  payload += tagBytes(103, 5) + std::string(4, '\x02');
  beankey::v2::Envelope parsed;
  assert(parsed.ParseFromString(payload));
  assert(parsed.protocol_version() == 2);
  assert(parsed.request_id() == 300);
  assert(parsed.session_id() == "ab");
  assert(parsed.body_case() == beankey::v2::Envelope::kRequest);
  assert(parsed.request().payload_case() ==
         beankey::v2::Request::kResetSession);

  // Unknown fields inside a nested message are skipped the same way.
  beankey::v2::KeyEvent key;
  key.set_action(beankey::v2::USER_ACTION_INPUT);
  key.set_input("a");
  std::string keyBytes = key.SerializeAsString();
  keyBytes += tagBytes(50, 0) + varintBytes(1);
  keyBytes += tagBytes(51, 2) + varintBytes(2) + std::string("xy");
  const std::string requestBytes =
      tagBytes(13, 2) + varintBytes(keyBytes.size()) + keyBytes;
  const std::string envelopeBytes =
      tagBytes(10, 2) + varintBytes(requestBytes.size()) + requestBytes;
  beankey::v2::Envelope nested;
  assert(nested.ParseFromString(envelopeBytes));
  assert(nested.request().payload_case() == beankey::v2::Request::kKeyEvent);
  assert(nested.request().key_event().input() == "a");
}

void testCodecRejectsInvalidPayload() {
  beankey::v2::Envelope envelope;
  for (const std::uint32_t wireType : {3U, 4U, 6U, 7U}) {
    assert(!envelope.ParseFromString(tagBytes(9, wireType)));
  }
  // Field number zero is never valid.
  assert(!envelope.ParseFromString(varintBytes(0)));
  assert(!envelope.ParseFromString(varintBytes(2)));
  // The tag itself must fit in 32 bits, which bounds the field number.
  assert(!envelope.ParseFromString(std::string("\x85\x80\x80\x80\x10", 5)));
  // A known field with the wrong wire type is a malformed payload.
  assert(!envelope.ParseFromString(std::string("\x0a\x00", 2)));
  // Truncated varint and truncated length-delimited payload.
  assert(!envelope.ParseFromString(std::string("\x80", 1)));
  assert(!envelope.ParseFromString(std::string("\x08\x80", 2)));
  assert(!envelope.ParseFromString(std::string("\x12\x03" "ab", 4)));
  assert(!envelope.ParseFromString(tagBytes(102, 2) + varintBytes(1000)));
  // Varint overflows beyond 64 bits.
  assert(!envelope.ParseFromString(std::string("\x10", 1) +
                                   std::string(10, '\x80')));
  assert(!envelope.ParseFromString(std::string("\x10", 1) +
                                   std::string(9, '\x80') +
                                   std::string("\x02", 1)));

  beankey::v2::Envelope valid;
  valid.set_request_id(300);
  valid.set_session_id("session");
  const std::string encoded = valid.SerializeAsString();
  assert(envelope.ParseFromString(encoded));
  assert(!envelope.ParseFromString(encoded.substr(0, encoded.size() - 1)));
}

void testCodecWireFormat() {
  beankey::v2::Envelope envelope;
  envelope.set_protocol_version(2);
  envelope.set_request_id(300);
  envelope.set_session_id("ab");
  assert(envelope.SerializeAsString() ==
         std::string("\x08\x02\x10\xac\x02\x1a\x02", 7) + "ab");

  beankey::v2::Envelope empty;
  assert(empty.SerializeAsString().empty());
  beankey::v2::Envelope parsedEmpty;
  assert(parsedEmpty.ParseFromString(empty.SerializeAsString()));
  assert(parsedEmpty.body_case() == beankey::v2::Envelope::BODY_NOT_SET);
  assert(parsedEmpty.protocol_version() == 0);

  beankey::v2::StateResponse state;
  state.set_input_state(beankey::v2::INPUT_STATE_NONE);
  assert(state.SerializeAsString() == std::string("\x58\x01", 2));

  beankey::v2::Envelope copy;
  const std::string encoded = envelope.SerializeAsString();
  assert(copy.ParseFromArray(encoded.data(), static_cast<int>(encoded.size())));
  assert(copy.request_id() == 300);
  assert(!copy.ParseFromArray(nullptr, 1));
  assert(!copy.ParseFromArray(encoded.data(), -1));
}

int openListener(const std::string &socketPath, sockaddr_un &address) {
  const int listener = createListenerSocket();
  assert(listener >= 0);
  address = sockaddr_un{};
  address.sun_family = AF_UNIX;
  std::memcpy(address.sun_path, socketPath.c_str(), socketPath.size() + 1);
  assert(bind(listener, reinterpret_cast<const sockaddr *>(&address),
              sizeof(address)) == 0);
  assert(listen(listener, 1) == 0);
  return listener;
}

} // namespace

int main() {
  testCodecRoundTrip();
  testCodecSInt32();
  testCodecOneof();
  testCodecRepeatedCandidates();
  testCodecUtf8();
  testCodecUnknownFields();
  testCodecRejectsInvalidPayload();
  testCodecWireFormat();

  std::array<char, 64> directoryTemplate{};
  std::strcpy(directoryTemplate.data(), "/tmp/beankey-client-test.XXXXXX");
  const char *directory = mkdtemp(directoryTemplate.data());
  assert(directory != nullptr);
  const std::string socketPath = std::string(directory) + "/daemon.sock";
  sockaddr_un address{};

  // The error model only accepts a state response. A retained correlated
  // protocol envelope is still a protocol failure, and an empty response or a
  // disconnected request is never ok.
  {
    ClientResponse response;
    assert(!response.ok());
    response.envelope.emplace();
    assert(!response.ok());
    response.envelope->mutable_response()->mutable_state_response();
    assert(response.ok());
    response.envelope->mutable_response()->mutable_protocol_error()->set_code(
        beankey::v2::ProtocolError::CODE_UNKNOWN_SESSION);
    assert(response.envelope->response().has_protocol_error());
    assert(!response.ok());
    response.kind = ClientErrorKind::Protocol;
    assert(!response.ok());

    Client disconnected(socketPath);
    const auto reply = disconnected.request(
        makeRequest(1, "not-connected"), std::chrono::milliseconds(10));
    assert(reply.kind == ClientErrorKind::Transport);
    assert(reply.connectionLevel);
    assert(!reply.error.has_value());
    assert(!reply.ok());
  }

  // A successful request returns the response envelope and keeps the socket.
  {
    const int listener = openListener(socketPath, address);
    std::thread server([listener] {
      const int connection = acceptConnection(listener);
      assert(connection >= 0);
      beankey::v2::Envelope request;
      assert(request.ParseFromString(readFrame(connection)));
      assert(request.body_case() == beankey::v2::Envelope::kRequest);
      assert(request.request().payload_case() ==
             beankey::v2::Request::kResetSession);
      writeFrame(connection,
                 makeStateResponse(request).SerializeAsString());
      close(connection);
      close(listener);
    });

    Client client(socketPath);
    bool launched = false;
    assert(client.ensureConnected([&launched] {
      launched = true;
      return true;
    }, std::chrono::milliseconds(500)));
    assert(!launched);
    const auto request = makeRequest(7, "client-test");
    const auto response = client.request(request, std::chrono::milliseconds(500));
    assert(response.ok());
    assert(response.kind == ClientErrorKind::None);
    assert(response.envelope->request_id() == 7);
    assert(response.envelope->response().state_response().consumed());
    assert(response.envelope->response().state_response().preedit() == "かな");
    assert(client.connected());
    server.join();
    client.disconnect();
    assert(unlink(socketPath.c_str()) == 0);
  }

  enum class ResponseCase {
    WrongVersion,
    WrongRequestId,
    WrongSessionId,
    CorrelatedProtocolError,
    ConnectionProtocolError,
    EmptyResponse,
  };
  for (const auto responseCase :
       {ResponseCase::WrongVersion, ResponseCase::WrongRequestId,
        ResponseCase::WrongSessionId, ResponseCase::CorrelatedProtocolError,
        ResponseCase::ConnectionProtocolError, ResponseCase::EmptyResponse}) {
    const int listener = openListener(socketPath, address);
    std::thread server([listener, responseCase] {
      const int connection = acceptConnection(listener);
      assert(connection >= 0);
      beankey::v2::Envelope request;
      assert(request.ParseFromString(readFrame(connection)));
      auto response = makeStateResponse(request);
      switch (responseCase) {
      case ResponseCase::WrongVersion:
        response.set_protocol_version(response.protocol_version() + 1);
        break;
      case ResponseCase::WrongRequestId:
        response.set_request_id(response.request_id() + 1);
        break;
      case ResponseCase::WrongSessionId:
        response.set_session_id(response.session_id() + "-other");
        break;
      case ResponseCase::CorrelatedProtocolError:
        *response.mutable_response()->mutable_protocol_error() = [] {
          beankey::v2::ProtocolError error;
          error.set_code(beankey::v2::ProtocolError::CODE_UNKNOWN_SESSION);
          error.set_message("unknown session");
          return error;
        }();
        break;
      case ResponseCase::ConnectionProtocolError:
        // Connection-level errors carry request_id 0 and must survive the
        // request-id check as a typed protocol failure.
        response.set_request_id(0);
        response.set_session_id("");
        response.mutable_response()->mutable_protocol_error()->set_code(
            beankey::v2::ProtocolError::CODE_UNSUPPORTED_VERSION);
        response.mutable_response()->mutable_protocol_error()->set_message(
            "unsupported protocol version 1");
        break;
      case ResponseCase::EmptyResponse:
        // A matched envelope whose Response wrapper has no payload is invalid.
        response.mutable_response()->Clear();
        break;
      }
      writeFrame(connection, response.SerializeAsString());
      close(connection);
      close(listener);
    });
    Client client(socketPath);
    assert(client.ensureConnected([] { return true; },
                                  std::chrono::milliseconds(500)));
    const auto request = makeRequest(9, "response-case");
    const auto reply = client.request(request, std::chrono::milliseconds(500));
    assert(reply.kind == ClientErrorKind::Protocol);
    assert(reply.error.has_value());
    assert(!reply.ok());
    switch (responseCase) {
    case ResponseCase::WrongVersion:
    case ResponseCase::WrongRequestId:
    case ResponseCase::WrongSessionId:
    case ResponseCase::EmptyResponse:
      assert(reply.connectionLevel);
      assert(reply.error->code() == beankey::v2::ProtocolError::CODE_INVALID_PAYLOAD);
      assert(!client.connected());
      break;
    case ResponseCase::CorrelatedProtocolError:
      assert(!reply.connectionLevel);
      assert(reply.error->code() == beankey::v2::ProtocolError::CODE_UNKNOWN_SESSION);
      assert(reply.envelope.has_value());
      assert(client.connected());
      break;
    case ResponseCase::ConnectionProtocolError:
      assert(reply.connectionLevel);
      assert(reply.error->code() ==
             beankey::v2::ProtocolError::CODE_UNSUPPORTED_VERSION);
      assert(reply.error->message().find('1') != std::string::npos);
      assert(!client.connected());
      break;
    }
    server.join();
    assert(unlink(socketPath.c_str()) == 0);
  }

  // A frame longer than the shared 1 MiB limit is a protocol failure.
  {
    const int listener = openListener(socketPath, address);
    std::thread server([listener] {
      const int connection = acceptConnection(listener);
      assert(connection >= 0);
      assert(!readFrame(connection).empty());
      writeLength(connection, static_cast<std::uint32_t>(
                                  Client::kMaximumMessageSize + 1));
      close(connection);
      close(listener);
    });
    Client client(socketPath);
    assert(client.ensureConnected([] { return true; },
                                  std::chrono::milliseconds(500)));
    const auto reply =
        client.request(makeRequest(1, "oversized"), std::chrono::milliseconds(500));
    assert(reply.kind == ClientErrorKind::Protocol);
    assert(reply.connectionLevel);
    assert(reply.error->code() == beankey::v2::ProtocolError::CODE_MESSAGE_TOO_LARGE);
    assert(!client.connected());
    server.join();
    assert(unlink(socketPath.c_str()) == 0);
  }

  // A malformed protobuf payload is a protocol failure, not a timeout.
  {
    const int listener = openListener(socketPath, address);
    std::thread server([listener] {
      const int connection = acceptConnection(listener);
      assert(connection >= 0);
      assert(!readFrame(connection).empty());
      writeFrame(connection, std::string(1, static_cast<char>(0xff)));
      close(connection);
      close(listener);
    });
    Client client(socketPath);
    assert(client.ensureConnected([] { return true; },
                                  std::chrono::milliseconds(500)));
    const auto reply =
        client.request(makeRequest(1, "malformed"), std::chrono::milliseconds(500));
    assert(reply.kind == ClientErrorKind::Protocol);
    assert(reply.connectionLevel);
    assert(!client.connected());
    server.join();
    assert(unlink(socketPath.c_str()) == 0);
  }

  for (const auto terminal :
       std::array<std::uint8_t, 4>{0x10, 0x7f, 0x80, 0xff}) {
    const int listener = openListener(socketPath, address);
    std::thread server([listener, terminal] {
      const int connection = acceptConnection(listener);
      assert(connection >= 0);
      assert(!readFrame(connection).empty());
      const std::array<std::uint8_t, 5> prefix{0x80, 0x80, 0x80, 0x80, terminal};
      assert(writeAll(connection, prefix.data(), prefix.size()));
      close(connection);
      close(listener);
    });
    Client client(socketPath);
    assert(client.ensureConnected([] { return true; },
                                  std::chrono::milliseconds(500)));
    const auto reply =
        client.request(makeRequest(1, "invalid-length"), std::chrono::milliseconds(500));
    assert(reply.kind == ClientErrorKind::Protocol);
    assert(reply.connectionLevel);
    assert(!client.connected());
    server.join();
    assert(unlink(socketPath.c_str()) == 0);
  }

  // A zero-timeout readiness probe still connects to a live daemon instead of
  // failing before the nonblocking connect can complete.
  {
    const int listener = openListener(socketPath, address);
    std::thread server([listener] {
      const int connection = acceptConnection(listener);
      assert(connection >= 0);
      assert(!readFrame(connection).empty());
      const auto request = makeRequest(3, "zero-timeout");
      auto response = makeStateResponse(request);
      writeFrame(connection, response.SerializeAsString());
      close(connection);
      close(listener);
    });
    Client client(socketPath);
    assert(client.ensureConnected([] { return true; },
                                  std::chrono::milliseconds(0)));
    const auto reply = client.request(makeRequest(3, "zero-timeout"),
                                      std::chrono::milliseconds(500));
    assert(reply.ok());
    server.join();
    client.disconnect();
    assert(unlink(socketPath.c_str()) == 0);
  }

  // tryConnect() performs one bounded attempt without a launcher, and reuses
  // an already connected transport.
  {
    Client missing(socketPath);
    assert(!missing.tryConnect());
    assert(!missing.connected());

    const int listener = openListener(socketPath, address);
    Client client(socketPath);
    assert(client.tryConnect());
    assert(client.connected());
    assert(client.tryConnect());
    client.disconnect();
    assert(!client.connected());
    close(listener);
    assert(unlink(socketPath.c_str()) == 0);
  }

  // A launcher that reports failure aborts the startup wait immediately.
  {
    bool launched = false;
    Client client(socketPath);
    const auto start = std::chrono::steady_clock::now();
    assert(!client.ensureConnected([&launched] {
      launched = true;
      return false;
    }, std::chrono::seconds(30)));
    assert(launched);
    assert(std::chrono::steady_clock::now() - start <
           std::chrono::seconds(2));
  }

  bool missingLaunch = false;
  Client missing(socketPath);
  assert(!missing.ensureConnected([&missingLaunch] {
    missingLaunch = true;
    return true;
  }, std::chrono::milliseconds(50)));
  assert(missingLaunch);

  assert(rmdir(directory) == 0);
  return 0;
}
