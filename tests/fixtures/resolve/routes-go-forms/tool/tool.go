package tool

import "github.com/urfave/cli/v3"

var serveCmd = &cli.Command{Name: "serve", Action: serve}

func cleanCmd() *cli.Command {
	return &cli.Command{Name: "clean", Action: clean}
}

func main() {
	app := &cli.Command{Name: "tool", Commands: []*cli.Command{serveCmd, cleanCmd()}}
	app.Run(nil, nil)
}

func serve() {}
func clean() {}
