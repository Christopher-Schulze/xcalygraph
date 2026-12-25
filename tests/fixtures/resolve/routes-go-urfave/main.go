package main

import (
	"context"
	"os"

	"github.com/urfave/cli/v3"
)

func main() {
	app := &cli.Command{
		Name: "shop",
		Commands: []*cli.Command{
			{Name: "task", Commands: []*cli.Command{
				{Name: "cancel", Aliases: []string{"stop"}, Before: check, Action: cancelTask},
			}},
		},
	}
	app.Run(context.Background(), os.Args)
}

func check(ctx context.Context, c *cli.Command) (context.Context, error) { return ctx, nil }
func cancelTask(ctx context.Context, c *cli.Command) error               { return nil }
