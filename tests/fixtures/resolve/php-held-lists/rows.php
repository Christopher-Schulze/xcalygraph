<?php

namespace App;

class Row { public function run(): int { return 1; } }

class Cell { public function run(): int { return 2; } }

enum Kind: string
{
    case Small = 's';

    public function run(): int { return 3; }
}

/** @return Row[] */
function rows(): array { return []; }

function plain() { return new Row(); }

function made() { yield new Row(); }

class Shelf
{
    private $rows = [];
    private $row;

    public function __construct() { $this->row = new Row(); }

    public function add(): void { $this->rows[] = new Row(); }

    public function swap($given): void { $this->row = $given->load(); }

    public function each(): void { foreach ($this->rows as $row) { $row->run(); } }

    public function perhaps(): void { $this->row->run(); }
}

function called(): void { foreach (rows() as $row) { $row->run(); } }

function first(): void { rows()[0]->run(); }

function local(): void { $all = rows(); foreach ($all as $row) { $row->run(); } }

function filled(): void { $all = ['a' => new Row()]; $all['a']->run(); }

function yielded(): void { foreach (made() as $row) { $row->run(); } }

function mapped(): void { array_map(fn($row) => $row->run(), rows()); }

function sorted(array $all): void
{
    $all = rows();
    usort($all, fn($a, $b) => $a->run() <=> 1);
}

function many(Row ...$all): void { foreach ($all as $row) { $row->run(); } }

function popped(): void { $all = rows(); while ($row = array_pop($all)) { $row->run(); } }

function result(): void { plain()->run(); }

function chosen(bool $new): void { $row = $new ? new Row() : plain(); $row->run(); }

function kind(): void { Kind::Small->run(); }

function parsed(): void { Kind::from('s')->run(); }

function cases(): void { foreach (Kind::cases() as $kind) { $kind->run(); } }

// Two classes in one list, and a list that nobody states.
function mixed(): void { $all = [new Row(), new Cell()]; $all[0]->run(); }

function open(array $all): void { foreach ($all as $row) { $row->run(); } }
