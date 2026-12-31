<?php
namespace Shop\Lexer;
use Shop;
use Shop\Handler;
class Emulative {
    public function run(): void {
        $c = new Handler\Collecting();
        $c->all();
        $d = new Shop\Handler\Collecting();
        $d->all();
        (new Handler\Collecting())->all();
        $e = new namespace\Inner();
        $e->go();
    }
}
class Inner { public function go(): void {} }
class All2 { public function all(): array { return []; } }
