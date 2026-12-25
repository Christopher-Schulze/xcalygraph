package users

import "github.com/gin-gonic/gin"

func Register(router *gin.RouterGroup) {
	router.POST("/login", Login)
}

func Profile(router *gin.RouterGroup) {
	router.DELETE("/:name/follow", limit, Unfollow)
}

func Never(router *gin.RouterGroup) {
	router.GET("/never", Ghost)
}

func Auth(required bool) gin.HandlerFunc { return func(c *gin.Context) {} }
func limit(c *gin.Context)               {}
func Login(c *gin.Context)               {}
func Unfollow(c *gin.Context)            {}
func Ghost(c *gin.Context)               {}
