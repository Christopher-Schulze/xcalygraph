#include "crow.h"

int show(int id) { return id; }

int main() {
  crow::SimpleApp app;
  CROW_ROUTE(app, "/orders/<int>").methods("GET"_method)([](int id) { return show(id); });
  app.port(80).run();
}
