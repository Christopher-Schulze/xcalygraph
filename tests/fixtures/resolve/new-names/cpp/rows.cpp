struct Row { void run() {} };
struct Fox { void run() {} };

void behind(Row row) {
  { Fox row; row.run(); }
  row.run();
}

void lambda(Row row) {
  each([](Fox row) { row.run(); });
  row.run();
}
