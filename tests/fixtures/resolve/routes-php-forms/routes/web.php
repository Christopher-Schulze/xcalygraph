<?php

use App\Http\PageController;
use Illuminate\Support\Facades\Route;

# Route::get('/hash', [PageController::class, 'show']);
Route::middleware(['auth', 'log'])->group(function () {
    Route::get('/open', [PageController::class, 'show'])->withoutMiddleware('auth');
    Route::put('/pages/{page}', [PageController::class, 'update'])->can('update', 'page');
});
Route::singleton('profile', PageController::class);
Route::resource('photos.comments', PageController::class)->shallow()->only(['index', 'show']);
