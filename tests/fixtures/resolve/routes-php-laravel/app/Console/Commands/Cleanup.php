<?php

namespace App\Console\Commands;

use Illuminate\Console\Command;

class Cleanup extends Command
{
    protected $signature = 'shop:cleanup {--force}';

    public function handle() {}
}
