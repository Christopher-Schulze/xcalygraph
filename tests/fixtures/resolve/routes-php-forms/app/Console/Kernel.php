<?php

namespace App\Console;

use App\Models\Schedule as Plan;
use Illuminate\Console\Command;
use Illuminate\Console\Scheduling\Schedule;

class Cleanup extends Command
{
    protected $signature = 'shop:cleanup {--force}';

    public function handle()
    {
        $signature = 'test-signature';
    }
}

class Kernel
{
    protected function schedule(Schedule $schedule)
    {
        $schedule->command(Cleanup::class)->daily();
        $schedule->command('shop:cleanup --force')->hourly();
    }
}
