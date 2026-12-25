package cmd

import "github.com/spf13/cobra"

func newRoot() *cobra.Command {
	root := cobra.Command{Use: "shop", PersistentPreRun: setup}
	root.AddCommand(&cobra.Command{Use: "inline", Run: inline})
	root.AddCommand(newUser())
	initBench(&root)
	root.AddCommand(more()...)
	return &root
}

func newUser() *cobra.Command {
	cmd := cobra.Command{Use: "user", PersistentPreRun: login}
	cmd.AddCommand(&cobra.Command{Use: "add", Run: add})
	return &cmd
}

func more() []*cobra.Command {
	return []*cobra.Command{newLate()}
}

func newLate() *cobra.Command {
	return &cobra.Command{Use: "late", Run: bench}
}

func initBench(parent *cobra.Command) {
	parent.AddCommand(&cobra.Command{Use: "bench", Run: bench})
}

func Execute() { newRoot().Execute() }

func setup(cmd *cobra.Command, args []string)  {}
func login(cmd *cobra.Command, args []string)  {}
func inline(cmd *cobra.Command, args []string) {}
func add(cmd *cobra.Command, args []string)    {}
func bench(cmd *cobra.Command, args []string)  {}
