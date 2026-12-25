<?php

use App\Console\Commands\Cleanup;
use Illuminate\Support\Facades\Schedule;

Schedule::command(Cleanup::class)->dailyAt('03:00');
