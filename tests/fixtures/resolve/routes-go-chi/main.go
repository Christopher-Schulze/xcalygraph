package main

import (
	"net/http"

	"github.com/go-chi/chi/v5"
)

func main() {
	r := chi.NewRouter()
	r.Use(logger)
	r.Route("/articles", func(r chi.Router) {
		r.With(paginate).Get("/", listArticles)
		r.Route("/{articleID}", func(r chi.Router) {
			r.Use(articleCtx)
			r.Put("/", updateArticle)
		})
	})
	r.Mount("/admin", adminRouter())
	http.ListenAndServe(":80", r)
}
