import 'package:checks/checks.dart';
void inv(Object p) { } //@inv
void nt<R>(Object s) { } //@nt
class Xs { final List l; const Xs(this.l); } //@xs
class Xt { const Xt(String a); } //@xt
Xs seq(Object? o) => Xs([]); //@seq
void a1() { final p = 1; const r = ('a', 'b'); inv(p); } //= inv
void a2() { nt<List<String?>>((s) => 1); } //= nt
void a3() { nt<String?>((s) => 1); } //= nt
void a4() { nt<String>((s) => 1); } //= nt
void a5() { inv(Xs([const Xt('a'), const Xt('b')])); } //= inv xs xt
void a6() { inv(Xs([Xt('a')])); } //= inv xs xt
void a7() { inv([seq('a')]); } //= inv seq
void a8() { inv({const Xt('a'): seq('b')}); } //= inv seq xt
void a9() { inv([for (final e in []) seq(e)]); } //= inv seq
const ab = Xs([Xt('a')]); //= xs xt
void grp(String a, void Function() f, {bool skip = false}) { } //@grp
bool has() => true; //@has
void main() {
  grp('a', () {
    const r = ('a', 'b');
    inv(r); //= inv
    grp('b', () { inv(r); }, skip: !has()); //= inv grp has
    nt<String?>((s) => 1); //= nt
  });
}
extension Is on Iterable<StreamSubscription<int>> { void pa() { } } //@pa
extension Is2<T> on Iterable<T> { void pb() { } T? pc() => null; } //@pb
extension Is3 on Subject<String> { void pd() { } } //@pd
extension Is4<T> on Subject<Iterable<T>> { void pe() { } } //@pe
extension Ls<T> on List<T> { void pf() { } } //@pf
void b1(List<StreamSubscription<int>> s) { s.pa(); } //= pa
void b2(Iterable<StreamSubscription<int>> s) { s.pb(); } //= pb
void b3() { late List<StreamSubscription<int>> s; s = []; s.pb(); } //= pb
void b4() { [1, 2].pf(); <int>[].pf(); } //= pf
void b5() { check('a').pd(); } //= pd
void b6() { check('a').isNotNull().pd(); } //= pd
void b7(List<int> a) { check(a).pe(); } //= pe
extension Is5<R> on Subject<Pr<R>> { void parse(String a) { } } //@pg
void c1(Pr<int> p) { check(p).parse('a'); } //= pg
void c2(Pr<int> p) { check(p).parse('a')..isA; } //= pg
void c3(Pr<int> p) { check(p)..parse('a')..parse('b'); } //= pg
void c4(Pr<int> p) { check(because: 'a', p).parse('a').isSuccess..isAtEnd; } //= pg
class Pr<T> { void parse(String a) { } } //@pr
