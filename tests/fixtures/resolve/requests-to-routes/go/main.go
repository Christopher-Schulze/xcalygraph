package main

import (
	"net/http"

	"github.com/gorilla/mux"
)

var baseURL = ""

func main() {
	r := mux.NewRouter()
	r.HandleFunc(baseURL+"/products/{id}", showProduct).Methods(http.MethodGet)
	r.HandleFunc("/cart", addToCart).Methods("POST")
	http.ListenAndServe(":80", r)
}

func showProduct(w http.ResponseWriter, r *http.Request) {}

func addToCart(w http.ResponseWriter, r *http.Request) {}
