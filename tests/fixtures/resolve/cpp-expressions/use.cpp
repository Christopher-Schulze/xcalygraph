#include <algorithm>
#include "rows.h"

void braced() {
  auto row = Row{};
  row.open();
}

void chosen(bool wide, Row one, Row other) { (wide ? one : other).open(); }

void added(Row row) { (row + row).open(); }

void taken_away(Row row) {
  auto page = row - 1;
  page.open();
}

void called(Row row) { row(1).open(); }

void starred(Row row) { (*row).open(); }

void pointed(Row* row) { (*row).open(); }

void arrow(Held held) { held->open(); }

void dot(Held held) { held.open(); }

void function(Store& store) { store.make(1).open(); }

void part(Store& store) { std::get<1>(store.both).open(); }

void paired(Row row, Page page) {
  auto both = std::make_pair(row, page);
  both.second.open();
}

void found(Store& store) {
  auto it = std::find_if(store.rows.begin(), store.rows.end(), [](const Row& row) { return true; });
  it->open();
}

void sorted(Store& store) {
  std::for_each(store.rows.begin(), store.rows.end(), [](auto& row) { row.open(); });
}

void inserted(Store& store) {
  auto [it, done] = store.pages.emplace(1, Page{});
  it->second.open();
}

void own_list(Shelf<Page>& shelf) {
  for (auto& page : shelf) page.open();
}

void own_pair(Pair pair) {
  auto& [row, page] = pair;
  page.open();
}

void array() {
  Row rows[3];
  for (auto& row : rows) row.open();
}

void iterator(std::vector<Page>::iterator it) { (*it).open(); }

void templates(Row row, std::vector<Page>& pages) {
  same(row).open();
  build<Page>().open();
}

void template_of_list(std::vector<Page>& pages) { first(pages).open(); }

void unknown_branch(bool wide) { (wide ? load() : load()).open(); }

void unknown_sort(Other& other) {
  my::for_each(other.begin(), other.end(), [](auto& row) { row.open(); });
}

void open_template() { build().open(); }
