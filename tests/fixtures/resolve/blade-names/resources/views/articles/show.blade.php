{{-- Größe: @include('partials.empty') --}}
@extends('layouts.admin')
@section('admin')
    <h1>äöü {{ $article->title() }}</h1>
    @includeWhen($article, 'partials.meta', [
        'article' => $article,
    ])
    @@include('partials.empty')
    mail@include.com
    @verbatim
        @include('partials.empty') {{ route('about') }} <x-card/>
    @endverbatim
    <x-alert type="a > b" :article="$article">
        <x-slot:title>{{ excerpt('x') }}</x-slot>
    </x-alert>
    <x-card />
    <x-heroicon-o-x />
    <livewire:like-button :count="1" />
    @money(5)
    @if ($errors->has('x')) {{ App\Models\Article::DRAFT }} @endif
    <a href="{{ route('articles.show', $article) }}">@{{ route('about') }}</a>
@endsection
@section('sidebar')
    @parent
@endsection
@push('scripts')
    <script></script>
@endpush
