<?php
namespace Shop\Tree;
class UseTest {
    public function go2(): void {
        $parser = new Parser\Php7();
        $x = $parser->parse('a');
        $this->held(new Parser\Php7())->parse('b');
        $q = ($this->p ?? $this->make2())->parse('c');
    }
    private ?Parser $p = null;
    private function make2(): Parser { return new Parser\Php7(); }
    private function held(Parser $p): Parser { return $p; }
}
class LazyOne extends Expr { public function b(array $bs): void { foreach ($this->bs as $b) { $b->parse('x'); } }
    /** @var iterable<Parser> */
    private iterable $bs;
}
