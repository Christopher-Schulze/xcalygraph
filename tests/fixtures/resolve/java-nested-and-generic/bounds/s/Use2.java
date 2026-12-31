package s;
class Use2 {
  void a1() { Spec.Opt.builder("a"); } //= bobuilder
  void a2() { Spec.Opt.builder("a").build(); } //= bobuilder bobuild
  void a3(Spec.Opt.Builder b) { b.build(); } //= bobuild
  void a4(Spec.Opt.Builder b) { b.label("a").names("b"); } //= blabel bonames
  void a5(Spec.Opt.Builder b) { b.label("a").build(); } //= blabel bobuild
  void a6(Spec.Opt.Builder b) { b.names("a").build(); } //= bonames bobuild
  void a7(Spec.Opt.Builder b) { b.label("a").self(); } //= blabel bselfo
  void a8(Spec.Opt.Builder b) { b.label("a").type(int.class); } //= blabel btype
}
