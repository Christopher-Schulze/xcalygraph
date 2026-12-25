<?php

namespace App\Models;

class Boot
{
    public function run()
    {
        Schedule::observe(Watcher::class);
    }
}
