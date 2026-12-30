#pragma once
#include "net.h"
namespace gui {
struct Row { void gui_row() {} };
struct Config {
  Row size() const;
};
struct Holder {
  Config held;
  net::Config far;
  void run() { held.size().gui_row(); }
  void away() { far.size().net_row(); }
};
namespace inner {
void deep(Config config) { config.size().gui_row(); }
}
}
