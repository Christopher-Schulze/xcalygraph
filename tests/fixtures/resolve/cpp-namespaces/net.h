#pragma once
namespace net {
struct Row { void net_row() {} };
struct Config {
  Row size() const { return {}; }
};
struct Holder {
  Config held;
  Config give() const;
  void run() { held.size().net_row(); }
};
}
