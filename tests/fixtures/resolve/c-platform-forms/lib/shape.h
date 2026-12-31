#ifndef SHAPE_H
#define SHAPE_H
#include <string>
#if defined(SHAPE_DEBUG)
#   // "(void)0" keeps the compiler quiet
#endif
class SHAPE_LIB Shape { //@shape
SHAPE_PUSH
SHAPE_IGNORE("-Wall")
  SHAPE_NODISCARD
  std::size_t
  count() const noexcept { return size_; } //@count
public:
  Shape *next() { return next_; } //@next
  bool SHAPE_CALL operator&&(const Shape &other) const;
  bool same(const Shape &other) const; //@samedecl
  template <typename T> T value() const { return T(); } //@value
private:
  std::size_t size_; Shape *next_;
};
template <typename T> T limit = T();
template <typename T> void sort(T) { } //@sort
struct Bus { template <auto F> void connect() { } }; //@bus
SHAPE_EXPORT extern template int Shape::value<int>() const;
#endif
