<?php
namespace App\Http\Controllers;

use App\Models\Article;
use Illuminate\Support\Facades\View;

class ArticleController
{
    public function show(Article $article)
    {
        return view('articles.show', ['article' => $article])->with('heading', 'x');
    }

    public function index(string $kind)
    {
        return view('articles.' . $kind);
    }

    public function preview(bool $wide)
    {
        return View::make($wide ? 'pages.about' : 'articles.show');
    }

    public function notes()
    {
        return $this->text('articles.show');
    }

    private function text(string $key): string
    {
        return $key;
    }
}
