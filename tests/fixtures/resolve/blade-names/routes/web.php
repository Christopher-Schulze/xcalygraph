<?php
use App\Http\Controllers\ArticleController;
use Illuminate\Support\Facades\Route;

Route::get('articles/{article}', [ArticleController::class, 'show'])->name('articles.show');
Route::view('about', 'pages.about')->name('about');
Route::prefix('admin')->name('admin.')->group(function () {
    Route::get('articles', [ArticleController::class, 'index'])->name('articles.show');
});
