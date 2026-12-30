#pragma once
#include <functional>
#include <map>
#include <memory>
#include <tuple>
#include <vector>

struct Page {
  void open() const;
};

struct Row {
  Page page;
  void open() const;
  Page operator+(const Row& other) const;
  Page operator()(int at) const;
  Page operator*() const;
};

Page operator-(const Row& row, int count);

struct Held {
  void open() const;
  const Page* operator->() const;
};

template <class T>
struct Shelf {
  T* begin();
  T* end();
  std::vector<T> items;
};

struct Pair {
  Row row;
  Page page;
};

struct Store {
  std::vector<Row> rows;
  std::map<int, Page> pages;
  std::tuple<Row, Page> both;
  std::function<Page(int)> make;
};

template <class T>
T same(T value);

template <class T>
T build();

template <class T>
T first(const std::vector<T>& values);
