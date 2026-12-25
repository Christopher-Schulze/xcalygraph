package main

import "github.com/labstack/echo/v4"

type Handler struct{}

func (h *Handler) Register(v1 *echo.Group) {
	user := v1.Group("/user", jwt)
	user.PUT("", h.Update, audit)
	v1.GET("/tags", h.Tags)
}

func (h *Handler) Update(c echo.Context) error { return nil }
func (h *Handler) Tags(c echo.Context) error   { return nil }

func jwt(next echo.HandlerFunc) echo.HandlerFunc   { return next }
func audit(next echo.HandlerFunc) echo.HandlerFunc { return next }
