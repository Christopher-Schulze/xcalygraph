package main

import (
	"demo/users"

	"github.com/gin-gonic/gin"
)

func main() {
	r := gin.Default()
	v1 := r.Group("/api")
	users.Register(v1.Group("/users"))
	v1.Use(users.Auth(true))
	users.Profile(v1.Group("/profiles"))
	r.Run()
}
