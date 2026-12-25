<?php

namespace App\Listeners;

use App\Events\UserWasBanned;

final class TellAdmins
{
    public function handle(UserWasBanned $event): void {}
}
