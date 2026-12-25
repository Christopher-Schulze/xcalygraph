<?php

namespace App\Jobs;

use Illuminate\Foundation\Bus\Dispatchable;

final class BanUser
{
    use Dispatchable;

    public function __construct(private int $id) {}

    public static function fromRequest(array $request): self
    {
        return new static($request['id']);
    }

    public function handle(): void {}
}
