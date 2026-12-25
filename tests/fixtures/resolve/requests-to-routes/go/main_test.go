package main

import (
	"fmt"
	"net/http"
	"net/http/httptest"
	"testing"
)

func TestProduct(t *testing.T) {
	httptest.NewRequest("GET", fmt.Sprintf("/products/%d", 1), nil)
}

func TestCart(t *testing.T) {
	srv := httptest.NewServer(nil)
	http.NewRequest(http.MethodPost, srv.URL+"/cart", nil)
	http.NewRequest(http.MethodGet, srv.URL+"/cart", nil)
}
