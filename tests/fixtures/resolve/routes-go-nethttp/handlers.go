package main

import "net/http"

func showUser(w http.ResponseWriter, r *http.Request)    {}
func admin(w http.ResponseWriter, r *http.Request)       {}
func createOrder(w http.ResponseWriter, r *http.Request) {}
func oldUser(w http.ResponseWriter, r *http.Request)     {}
func missing() string                                    { return "" }

func requireAdmin(next http.Handler) http.Handler { return next }

type cache struct{}

func newCache() *cache                              { return &cache{} }
func (c *cache) Get(key string, load func() string) {}
