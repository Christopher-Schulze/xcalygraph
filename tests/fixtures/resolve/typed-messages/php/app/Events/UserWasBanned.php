<?php

namespace App\Events;

final class UserWasBanned
{
    public function __construct(public int $id) {}
}
