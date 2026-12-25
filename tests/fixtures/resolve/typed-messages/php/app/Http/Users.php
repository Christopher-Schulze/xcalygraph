<?php

namespace App\Http;

use App\Events\UserWasBanned;
use App\Jobs\BanUser;

final class Users
{
    public function made(): void
    {
        $this->dispatchSync(new BanUser(1));
    }

    public function called(): void
    {
        BanUser::dispatch(1);
    }

    public function built(array $request): void
    {
        $this->dispatch(
            BanUser::fromRequest($request),
        );
    }

    public function told(): void
    {
        event(new UserWasBanned(1));
    }

    public function other(): void
    {
        $this->dispatch('BanUser');
        $job = new BanUser(1);
        $this->save($job);
    }

    public function held(): void
    {
        $job = new BanUser(1);
        dispatch($job);
    }
}
