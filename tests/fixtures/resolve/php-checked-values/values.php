<?php

class Page
{
    public function open(): void {}
}

class Row
{
    public function open(): void {}
    public function page(): Page { return new Page(); }
}

class Leaf extends Row
{
    public function open(): void {}
}

function load(): Row
{
    return new Row();
}

class Store
{
    private Row $row;
    private Page $page;

    public function __construct() { $this->row = new Row(); }

    public function arm(): void
    {
        match (true) {
            $this->row instanceof Leaf => $this->row->open(),
            default => null,
        };
    }

    public function refused(): void
    {
        if (!$this->row instanceof Page) {
            throw new \Exception();
        }
        $this->row->open();
    }

    public function several(): void
    {
        [$row, $page] = [$this->row, $this->page];
        $page->open();
    }

    public function bracketed(): void { ($this->page)->open(); }
}

function left_over(Row|Page $item): void
{
    if ($item instanceof Row) {
        return;
    }
    $item->open();
}

function either(Row|Page $item): void { $item->open(); }

function closure(): void
{
    $make = fn() => new Page();
    $make()->open();
}

function returned(Row $row): void
{
    $make = function () use ($row) {
        return $row->page();
    };
    $make()->open();
}

function handed(): void
{
    $make = load(...);
    $make()->open();
}

/** @param Row[] $rows */
function shifted(array $rows): void { array_shift($rows)->open(); }

/** @param Row[] $rows */
function parts(array $rows): void
{
    [$first, $second] = $rows;
    $second->open();
}

function defaulted(): void
{
    static $row = null;
    $row ??= new Row();
    $row->open();
}

function unknown_closure($given): void
{
    $make = fn() => $given;
    $make()->open();
}

function unknown_parts($given): void
{
    $row = new Row();
    [$row] = $given;
    $row->open();
}
