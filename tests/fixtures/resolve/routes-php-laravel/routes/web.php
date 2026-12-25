<?php

use App\Http\Controllers\OrderController;
use App\Http\Middleware\Admin;
use Illuminate\Support\Facades\Route;

Route::get('orders/{order}', [OrderController::class, 'show'])->name('orders.show');
Route::prefix('admin')->middleware(Admin::class)->group(function () {
    Route::delete('orders/{order}', [OrderController::class, 'destroy']);
});
