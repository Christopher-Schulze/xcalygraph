<?php

namespace App\Command;

use Symfony\Component\Console\Attribute\AsCommand;
use Symfony\Component\Console\Command\Command;

#[AsCommand(name: 'shop:cleanup')]
class CleanupCommand extends Command
{
    protected function execute($input, $output): int { return 0; }
}
