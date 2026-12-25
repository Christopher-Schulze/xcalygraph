package main

import "github.com/gofiber/fiber/v2"

func main() {
	app := fiber.New()
	v1 := app.Group("/api/v1", auth)
	v1.Post("/users", createUser)
	app.Static("/", "./public")
	app.Use(notFound)
	app.Listen(":3000")
}

func auth(c *fiber.Ctx) error       { return c.Next() }
func createUser(c *fiber.Ctx) error { return nil }
func notFound(c *fiber.Ctx) error   { return nil }
