@each('partials.row', $article->rows, 'row', 'partials.empty')
{{ $article->title() }}
