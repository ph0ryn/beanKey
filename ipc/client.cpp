#include "client.h"

#include <fcntl.h>
#include <sys/poll.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

#include <algorithm>
#include <array>
#include <cerrno>
#include <chrono>
#include <climits>
#include <cstdint>
#include <cstring>
#include <thread>
#include <utility>

namespace beankey {
namespace {

// A nonblocking connect can report EINPROGRESS without the peer accepting yet.
// Even a zero-millisecond readiness probe must observe that completion.
constexpr auto kMinimumConnectBudget = std::chrono::milliseconds(10);

std::array<std::uint8_t, 5> encodeLength(std::size_t size,
                                         std::size_t &encodedSize) {
  std::array<std::uint8_t, 5> encoded{};
  auto value = static_cast<std::uint32_t>(size);
  encodedSize = 0;
  do {
    auto byte = static_cast<std::uint8_t>(value & 0x7fU);
    value >>= 7U;
    if (value != 0) {
      byte |= 0x80U;
    }
    encoded[encodedSize++] = byte;
  } while (value != 0);
  return encoded;
}

int configureSocket(int descriptor) {
#if defined(SO_NOSIGPIPE)
  // Linux suppresses SIGPIPE per send() with MSG_NOSIGNAL, while the BSD
  // sockets used by macOS need the socket-level option. Set it everywhere it
  // exists so a peer closing mid-write never kills the frontend.
  const int enabled = 1;
  if (setsockopt(descriptor, SOL_SOCKET, SO_NOSIGPIPE, &enabled,
                 sizeof(enabled)) != 0) {
    const int error = errno;
    close(descriptor);
    errno = error;
    return -1;
  }
#endif
  return descriptor;
}

int createNonblockingUnixSocket() {
#if defined(SOCK_CLOEXEC) && defined(SOCK_NONBLOCK)
  const int descriptor = socket(
      AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC | SOCK_NONBLOCK, 0);
  return descriptor < 0 ? -1 : configureSocket(descriptor);
#else
  const int descriptor = socket(AF_UNIX, SOCK_STREAM, 0);
  if (descriptor < 0) {
    return -1;
  }
  const int descriptorFlags = fcntl(descriptor, F_GETFD);
  const int statusFlags = fcntl(descriptor, F_GETFL);
  if (descriptorFlags < 0 || statusFlags < 0 ||
      fcntl(descriptor, F_SETFD, descriptorFlags | FD_CLOEXEC) < 0 ||
      fcntl(descriptor, F_SETFL, statusFlags | O_NONBLOCK) < 0) {
    const int error = errno;
    close(descriptor);
    errno = error;
    return -1;
  }
  return configureSocket(descriptor);
#endif
}

ClientResponse protocolFailure(v2::ProtocolError::Code code, std::string message,
                               bool connectionLevel) {
  ClientResponse result;
  result.kind = ClientErrorKind::Protocol;
  result.error.emplace();
  result.error->set_code(code);
  result.error->set_message(std::move(message));
  result.connectionLevel = connectionLevel;
  return result;
}

ClientResponse transportFailure(ClientErrorKind kind) {
  ClientResponse result;
  result.kind = kind;
  result.connectionLevel = true;
  return result;
}

} // namespace

Client::Client(std::string socketPath) : socketPath_(std::move(socketPath)) {}

Client::~Client() { disconnect(); }

bool Client::ensureConnected(const std::function<bool()> &launchDaemon,
                             std::chrono::milliseconds startupTimeout) {
  if (connected()) {
    return true;
  }
  const auto deadline = std::chrono::steady_clock::now() + startupTimeout;
  if (connectOnce(deadline) == IoStatus::Ok) {
    return true;
  }
  // A launcher that reports failure cannot produce a daemon, so waiting for
  // one would only delay the caller by the whole startup timeout.
  if (!launchDaemon || !launchDaemon()) {
    return false;
  }
  while (std::chrono::steady_clock::now() < deadline) {
    if (connectOnce(deadline) == IoStatus::Ok) {
      return true;
    }
    std::this_thread::sleep_for(std::chrono::milliseconds(25));
  }
  return false;
}

bool Client::tryConnect() {
  if (connected()) {
    return true;
  }
  const auto deadline =
      std::chrono::steady_clock::now() + kMinimumConnectBudget;
  return connectOnce(deadline) == IoStatus::Ok;
}

ClientResponse Client::request(const v2::Envelope &request,
                               std::chrono::milliseconds timeout) {
  if (!connected()) {
    return transportFailure(ClientErrorKind::Transport);
  }
  if (request.protocol_version() != kProtocolVersion) {
    disconnect();
    return protocolFailure(v2::ProtocolError::CODE_INVALID_PAYLOAD,
                           "request protocol version must be 2", true);
  }
  std::string payload;
  if (!request.SerializeToString(&payload)) {
    disconnect();
    return protocolFailure(v2::ProtocolError::CODE_INVALID_PAYLOAD,
                           "request could not be serialized", true);
  }
  if (payload.size() > kMaximumMessageSize) {
    disconnect();
    return protocolFailure(v2::ProtocolError::CODE_MESSAGE_TOO_LARGE,
                           "request exceeds the 1 MiB limit", true);
  }
  const auto deadline = std::chrono::steady_clock::now() + timeout;
  std::size_t prefixSize = 0;
  const auto prefix = encodeLength(payload.size(), prefixSize);
  // Coalesce the varint prefix and payload so a frame reaches the daemon in
  // one write instead of two scatter-gather calls.
  std::string frame(prefix.begin(), prefix.begin() + prefixSize);
  frame.append(payload);

  if (const auto status = writeAll(frame.data(), frame.size(), deadline);
      status != IoStatus::Ok) {
    disconnect();
    return transportFailure(status == IoStatus::Timeout
                                ? ClientErrorKind::Timeout
                                : ClientErrorKind::Transport);
  }

  std::uint32_t responseSize = 0;
  for (unsigned int index = 0; index < 5; ++index) {
    std::uint8_t byte = 0;
    if (const auto status = readAll(&byte, 1, deadline);
        status != IoStatus::Ok) {
      disconnect();
      return transportFailure(status == IoStatus::Timeout
                                  ? ClientErrorKind::Timeout
                                  : ClientErrorKind::Transport);
    }
    if (index == 4 && (byte & 0xf0U) != 0) {
      disconnect();
      return protocolFailure(v2::ProtocolError::CODE_INVALID_PAYLOAD,
                             "invalid varint frame length", true);
    }
    responseSize |= static_cast<std::uint32_t>(byte & 0x7fU) << (index * 7U);
    if ((byte & 0x80U) != 0) {
      continue;
    }
    if (responseSize > kMaximumMessageSize) {
      disconnect();
      return protocolFailure(v2::ProtocolError::CODE_MESSAGE_TOO_LARGE,
                             "response exceeds the 1 MiB limit", true);
    }
    std::string responsePayload(responseSize, '\0');
    if (const auto status =
            readAll(responsePayload.data(), responsePayload.size(), deadline);
        status != IoStatus::Ok) {
      disconnect();
      return transportFailure(status == IoStatus::Timeout
                                  ? ClientErrorKind::Timeout
                                  : ClientErrorKind::Transport);
    }
    v2::Envelope response;
    if (!response.ParseFromString(responsePayload)) {
      disconnect();
      return protocolFailure(v2::ProtocolError::CODE_INVALID_PAYLOAD,
                             "response is not a valid envelope", true);
    }
    if (response.body_case() == v2::Envelope::kResponse &&
        response.response().payload_case() ==
            v2::Response::kProtocolError) {
      // The daemon reports connection-level failures (unsupported version,
      // oversized frame, framing error) with request_id 0. Those must not be
      // mistaken for a stale response and silently dropped. A correlated
      // session error must still match the request it answers.
      const bool correlated =
          response.request_id() != 0 &&
          response.request_id() == request.request_id() &&
          response.protocol_version() == request.protocol_version() &&
          response.session_id() == request.session_id();
      auto result = protocolFailure(response.response().protocol_error().code(),
                                    response.response().protocol_error().message(),
                                    !correlated);
      if (correlated) {
        result.envelope = std::move(response);
      } else {
        disconnect();
      }
      return result;
    }
    if (response.body_case() != v2::Envelope::kResponse ||
        response.protocol_version() != request.protocol_version() ||
        response.request_id() != request.request_id() ||
        response.session_id() != request.session_id()) {
      disconnect();
      return protocolFailure(v2::ProtocolError::CODE_INVALID_PAYLOAD,
                             "response does not match the request", true);
    }
    if (!response.response().has_state_response() &&
        !response.response().has_protocol_error()) {
      // An empty Response wrapper carries no state and no error: treat it as a
      // framing-level failure so both frontends reset consistently.
      disconnect();
      return protocolFailure(v2::ProtocolError::CODE_INVALID_PAYLOAD,
                             "response has no payload", true);
    }
    ClientResponse result;
    result.envelope = std::move(response);
    return result;
  }
  disconnect();
  return protocolFailure(v2::ProtocolError::CODE_INVALID_PAYLOAD,
                         "invalid varint frame length", true);
}

void Client::disconnect() {
  if (socket_ >= 0) {
    close(socket_);
    socket_ = -1;
  }
}

bool Client::connected() const { return socket_ >= 0; }

Client::IoStatus Client::connectOnce(
    std::chrono::steady_clock::time_point deadline) {
  disconnect();
  sockaddr_un address{};
  if (socketPath_.empty() || socketPath_.size() >= sizeof(address.sun_path)) {
    return IoStatus::Transport;
  }
  socket_ = createNonblockingUnixSocket();
  if (socket_ < 0) {
    return IoStatus::Transport;
  }
  address.sun_family = AF_UNIX;
  std::memcpy(address.sun_path, socketPath_.c_str(), socketPath_.size() + 1);
  if (connect(socket_, reinterpret_cast<const sockaddr *>(&address),
              sizeof(address)) == 0) {
    return IoStatus::Ok;
  }
  if (errno != EINPROGRESS) {
    disconnect();
    return IoStatus::Transport;
  }
  const auto connectDeadline =
      std::max(deadline, std::chrono::steady_clock::now() + kMinimumConnectBudget);
  const auto status = wait(POLLOUT, connectDeadline);
  if (status != IoStatus::Ok) {
    disconnect();
    return status;
  }
  int error = 0;
  socklen_t size = sizeof(error);
  if (getsockopt(socket_, SOL_SOCKET, SO_ERROR, &error, &size) != 0 ||
      error != 0) {
    disconnect();
    return IoStatus::Transport;
  }
  return IoStatus::Ok;
}

Client::IoStatus Client::writeAll(const void *data, std::size_t size,
                                  std::chrono::steady_clock::time_point deadline) {
  const auto *current = static_cast<const std::uint8_t *>(data);
  while (size > 0) {
    const auto written = send(socket_, current, size, MSG_NOSIGNAL);
    if (written > 0) {
      current += written;
      size -= static_cast<std::size_t>(written);
      continue;
    }
    if (written < 0 && errno == EINTR) {
      continue;
    }
    if (written < 0 && (errno == EAGAIN || errno == EWOULDBLOCK)) {
      if (const auto status = wait(POLLOUT, deadline);
          status == IoStatus::Ok) {
        continue;
      } else {
        return status;
      }
    }
    return IoStatus::Transport;
  }
  return IoStatus::Ok;
}

Client::IoStatus Client::readAll(void *data, std::size_t size,
                                 std::chrono::steady_clock::time_point deadline) {
  auto *current = static_cast<std::uint8_t *>(data);
  while (size > 0) {
    const auto readSize = recv(socket_, current, size, 0);
    if (readSize > 0) {
      current += readSize;
      size -= static_cast<std::size_t>(readSize);
      continue;
    }
    if (readSize == 0) {
      return IoStatus::Transport;
    }
    if (errno == EINTR) {
      continue;
    }
    if (errno == EAGAIN || errno == EWOULDBLOCK) {
      if (const auto status = wait(POLLIN, deadline); status == IoStatus::Ok) {
        continue;
      } else {
        return status;
      }
    }
    return IoStatus::Transport;
  }
  return IoStatus::Ok;
}

Client::IoStatus Client::wait(short events,
                              std::chrono::steady_clock::time_point deadline) {
  while (true) {
    const auto remaining =
        std::chrono::duration_cast<std::chrono::milliseconds>(
            deadline - std::chrono::steady_clock::now());
    if (remaining.count() <= 0) {
      return IoStatus::Timeout;
    }
    pollfd descriptor{socket_, events, 0};
    const auto timeout =
        static_cast<int>(std::min<std::int64_t>(remaining.count(), INT_MAX));
    const int result = poll(&descriptor, 1, timeout);
    if (result > 0) {
      if ((descriptor.revents & events) != 0) {
        return IoStatus::Ok;
      }
      return IoStatus::Transport;
    }
    if (result == 0) {
      return IoStatus::Timeout;
    }
    if (errno == EINTR) {
      continue;
    }
    return IoStatus::Transport;
  }
}

} // namespace beankey
