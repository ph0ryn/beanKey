#pragma once

#include <chrono>
#include <cstddef>
#include <cstdint>
#include <functional>
#include <optional>
#include <string>

#include "beankey.pb.h"

namespace beankey {

enum class ClientErrorKind {
  None,
  Transport,
  Timeout,
  Protocol,
};

struct ClientResponse {
  ClientErrorKind kind = ClientErrorKind::None;
  std::optional<v2::Envelope> envelope;
  std::optional<v2::ProtocolError> error;
  // True when the failure invalidates the whole connection instead of only the
  // request's own session. Callers must discard the shared Client.
  bool connectionLevel = false;

  // Only a transport-level success carrying a state response is usable.
  // Protocol errors always set `kind` to Protocol, so they are never ok even
  // when the correlated envelope is retained for the caller.
  bool ok() const {
    return kind == ClientErrorKind::None && envelope.has_value() &&
           envelope->response().has_state_response();
  }
};

class Client final {
public:
  static constexpr std::uint32_t kProtocolVersion = 2;
  static constexpr std::size_t kMaximumMessageSize = 1024 * 1024;

  explicit Client(std::string socketPath);
  ~Client();

  Client(const Client &) = delete;
  Client &operator=(const Client &) = delete;

  // The launcher returns false when it cannot start a daemon at all (for
  // example a missing configuration file); that aborts the wait immediately.
  bool ensureConnected(const std::function<bool()> &launchDaemon,
                       std::chrono::milliseconds startupTimeout);
  // Makes one bounded connection attempt without starting a daemon or waiting
  // for a startup timeout. Callers poll this instead of passing a no-op
  // launcher to ensureConnected().
  bool tryConnect();
  ClientResponse request(const v2::Envelope &request,
                         std::chrono::milliseconds timeout);
  void disconnect();
  bool connected() const;

private:
  enum class IoStatus { Ok, Timeout, Transport };

  IoStatus connectOnce(std::chrono::steady_clock::time_point deadline);
  IoStatus writeAll(const void *data, std::size_t size,
                    std::chrono::steady_clock::time_point deadline);
  IoStatus readAll(void *data, std::size_t size,
                   std::chrono::steady_clock::time_point deadline);
  IoStatus wait(short events, std::chrono::steady_clock::time_point deadline);

  std::string socketPath_;
  int socket_ = -1;
};

} // namespace beankey
