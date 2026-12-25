package main

import "net/http"

func main() {
	mux := http.NewServeMux()
	mux.HandleFunc("GET /users/{id}", showUser)
	mux.Handle("/admin/", requireAdmin(http.HandlerFunc(admin)))
	api := http.NewServeMux()
	api.HandleFunc("POST /orders", createOrder)
	mux.Handle("/api/", http.StripPrefix("/api", api))
	// mux.HandleFunc("GET /old", oldUser)
	cache := newCache()
	cache.Get("/users", missing)
	http.ListenAndServe(":80", mux)
}
