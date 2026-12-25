class Reader {
 public:
  enum { kEof = 1, kBad };
  enum class Mode { kFast };
  int Read();
};
namespace ns { enum Level { kInfo, kError }; }
int Reader::Read() {
  if (x == kEof) return kBad;
  return ns::kInfo;
}
int far() { return kError; }
int other(int kFast) { return kFast + kEof; }
