<?php
namespace App\Models;

class Article
{
    const DRAFT = 'draft';

    public function title(): string
    {
        return '';
    }

    public function has(string $key): bool
    {
        return false;
    }
}
