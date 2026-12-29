<?php
namespace Shop;

class Row { public function open() {} }
class Cell { public function open() {} }

class Rows
{
    /** @var Row[] */
    private array $rows = [];
    private array $mixed = [];

    public function byIndex(int $id) { $row = $this->rows[$id]; $row->open(); }
    public function last() { $row = end($this->rows); $row->open(); }
    public function reversed() { foreach (array_reverse($this->rows) as $row) { $row->open(); } }

    /** @param Cell[] $cells */
    public function popped(array $cells) { $cell = array_pop($cells); $cell->open(); }

    public function unknown(int $id) { $row = $this->mixed[$id]; $row->open(); }
    public function nested(int $id) { $row = $this->rows[$id]->next; $row->open(); }
}
