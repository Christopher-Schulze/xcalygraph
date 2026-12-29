<?php
namespace Shop\Data;

use Shop\Data\Parts\Row;

interface RowSource
{
    /** @return Row[] */
    public function rows(): array;
}

class Rows implements RowSource
{
    /** @var array<string, Row> */
    public array $byName = [];

    public function rows(): array { return $this->byName; }
}
