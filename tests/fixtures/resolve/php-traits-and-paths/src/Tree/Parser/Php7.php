<?php
namespace Shop\Tree\Parser;
use Shop\Tree\Expr;
use Shop\Tree\Name;
class Php7 extends \Shop\Tree\ParserAbstract {
    public function run(Expr\Fetch $f): void {
        $f->name->lower2();
        $n = $f->name->lower2();
    }
}
