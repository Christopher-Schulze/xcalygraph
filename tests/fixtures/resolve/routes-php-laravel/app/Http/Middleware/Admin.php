<?php

namespace App\Http\Middleware;

class Admin
{
    public function handle($request, $next) { return $next($request); }
}
