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
