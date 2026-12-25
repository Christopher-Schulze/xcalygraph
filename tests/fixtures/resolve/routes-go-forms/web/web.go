package web

import (
	"net/http"

	"github.com/gorilla/mux"
)

type Store struct{}

func NewStore() *Store { return nil }

func listUsers(s *Store) http.HandlerFunc { return nil }

func auth(next http.Handler) http.Handler { return next }

func show(w http.ResponseWriter, r *http.Request) {}

func Routes(routes map[string]http.HandlerFunc) {
	root := http.NewServeMux()
	for path, handler := range routes {
		root.Handle(path, handler)
	}
	root.HandleFunc("GET /users", listUsers(NewStore()))
	root.Handle("/static/", http.FileServer(http.Dir("static")))
	api := http.NewServeMux()
	api.HandleFunc("GET /orders/{id}", show)
	root.Handle("/api/", auth(http.StripPrefix("/api", api)))
	http.ListenAndServe(":80", root)
}

func Gorilla() http.Handler {
	r := mux.NewRouter()
	r.Methods("POST").Path("/b").HandlerFunc(show)
	return r
}

func main() { Gorilla() }
