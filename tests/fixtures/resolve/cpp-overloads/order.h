#pragma once

namespace shop {

class Slice {
 public:
  Slice(const char* text);
};

class Key {
 public:
  Slice Encode() const;
};

class Order {
 public:
  int Compare(const Slice& a, const Slice& b) const;
  int Compare(const Key& a, const Key& b) const { return Compare(a.Encode(), b.Encode()); }
};

}  // namespace shop
