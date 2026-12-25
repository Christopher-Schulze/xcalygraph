package main

import (
	"net/http"

	"github.com/go-chi/chi/v5"
)

func adminRouter() http.Handler {
	r := chi.NewRouter()
	r.Use(adminOnly)
	r.Get("/accounts", listAccounts)
	return r
}

func unusedRouter() http.Handler {
	r := chi.NewRouter()
	r.Get("/ghost", ghost)
	return r
}

func listAccounts(w http.ResponseWriter, r *http.Request)  {}
func ghost(w http.ResponseWriter, r *http.Request)         {}
func listArticles(w http.ResponseWriter, r *http.Request)  {}
func updateArticle(w http.ResponseWriter, r *http.Request) {}
func logger(next http.Handler) http.Handler                { return next }
func paginate(next http.Handler) http.Handler              { return next }
func articleCtx(next http.Handler) http.Handler            { return next }
func adminOnly(next http.Handler) http.Handler             { return next }
