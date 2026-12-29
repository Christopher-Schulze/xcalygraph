<?php
namespace Shop;

use Shop\Data\Rows;
use Shop\Data\RowSource;

class Report
{
    private RowSource $source;

    public function __construct(RowSource $source, private Rows $kept) { $this->source = $source; }

    public function all()
    {
        foreach ($this->source->rows() as $row) {
            $row->open();
        }
    }

    public function one(string $name)
    {
        $row = $this->kept->byName[$name];
        $row->open();
    }

    public function silent()
    {
        foreach ($this->source->others() as $row) {
            $row->open();
        }
    }
}
