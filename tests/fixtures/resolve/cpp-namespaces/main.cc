#include "net.h"
#include "gui.h"

gui::Row gui::Config::size() const { return {}; }

void field_net(net::Holder holder) { holder.held.size().net_row(); }

void field_gui(gui::Holder holder) { holder.held.size().gui_row(); }

void result(net::Holder holder) { holder.give().size().net_row(); }

void used_space() {
  using namespace gui;
  Config config;
  config.size().gui_row();
}

void used_name() {
  using net::Config;
  Config config;
  config.size().net_row();
}

void two(net::Config* one, gui::Config* other) {
  other->size().gui_row();
}

namespace gui {
void inside(const Config& config) { config.size().gui_row(); }
}

struct Cell { void open() {} };
struct Page { void open() {} void close() {} };

struct Grid {
  Cell operator[](int at) const { return {}; }
  const Page* operator->() const { return nullptr; }
  void open() {}
};

void own_index(Grid grid) { grid[0].open(); }

void pointer_index(Grid* grids) { grids[0].open(); }

void array_index() {
  Grid grids[3];
  grids[1].open();
}

void own_arrow(Grid grid) { grid->close(); }
