<?php
namespace Shop;
/**
 * Builder.
 * @method $this where(string $a)
 * @method static Query all2() All of them.
 * @method Collector collect(int $n = 1)
 * @method void nothing()
 */
class Query {
    public function get(): array { return []; }
    public function next(): Query { return $this; }
}
class LateQuery extends Query { public function get(): array { return []; } }
class Base1 { public function boot(): void {} }
class Lazy1 extends Base1 {
    public function boot(): void { $this->real()->boot(); }
    public function real(): parent { return new Base1(); }
}
interface Out { public function write(): void; }
interface Console extends Out { public function error(): Out; }
class Styled implements Out { public function write(): void {} protected function error(): Out { return $this; } }
class Noise4 { public function get() {} public function next() {} public function boot() {} public function write() {} public function error() {} }
class DocUse {
    public function a(Query $q, LateQuery $l, Out $out): void {
        $q->where('a')->get();
        $l->where('a')->get();
        Query::all2()->get();
        $q->collect()->errors();
        $q = $q->next();
        $q->get();
        if ($out instanceof Console) {
            $out = $out->error();
            $out->write();
        }
    }
    public function b(Console $c): void {
        $c->error();
        $x = $c->error();
    }
    public function c2(Out $o): void {
        if ($o instanceof Console) {
            $o->error();
            $x = $o->error();
        }
    }
}
