<?php
namespace Shop;
abstract class Node {
    public function setAttribute($k, $v): void {}
    public function has($k): bool { return true; }
}
class Name extends Node { public function lower(): string { return ''; } }
class Ident extends Node { public function lower(): string { return ''; } }
class Arg { public ?Ident $name = null; }
class Expr extends Node {
    /** @var Name|Expr Node name */
    public $name;
    /** @var Arg[] */
    public array $args = [];
}
class Collector { public function errors(): array { return []; } }
class Noise {
    public function errors() {} public function lower() {} public function has($k) {}
    public function setAttribute($a, $b) {} public function go() {}
}
class Checks {
    public function a(?Collector $c = null): void {
        $c = $c ?? new Collector();
        $c->errors();
    }
    public function b(Expr $expr): void {
        if (!$expr->name instanceof Name) {
            return;
        }
        $n = $expr->name->lower();
    }
    public function c(array $stmts): void {
        $last = $stmts[count($stmts) - 1];
        if ($last instanceof Node) {
            $last->has('x');
        }
        foreach ($stmts as $s) {
            if ($s instanceof Name && $s->lower() === 'x') {
                $s->setAttribute('a', 1);
            }
        }
    }
    public function d(Expr $e): void {
        foreach ($e->args as $arg) {
            if ($arg->name !== null && $arg->name->lower() === 'x') {}
        }
    }
    private ?Collector $held = null;
    public function e(): void {
        ($this->held ?? new Collector())->errors();
        ($this->held ?: $this->make())->errors();
        (clone $this->held)->errors();
    }
    private function make(): Collector { return new Collector(); }
    private function parts(): array { return [new Collector(), new Name()]; }
    public function f(): void {
        list($c, $n) = $this->two();
        $c->errors();
        [$x, $y] = [new Collector(), new Name()];
        $x->errors();
        $y->lower();
    }
    /** @return array{Collector, Name} */
    private function two(): array { return []; }
}
