package cmd

import "github.com/spf13/cobra"

func init() {
	rootCmd.AddCommand(taskCmd)
	taskCmd.AddCommand(taskCancelCmd, newRunCmd())
	taskCancelCmd.Flags().StringP("id", "i", "", "task")
}

var taskCmd = &cobra.Command{Use: "task"}

var taskCancelCmd = &cobra.Command{
	Use:     "cancel <id>",
	Aliases: []string{"stop"},
	Run:     cancelTask,
}

var ghostCmd = &cobra.Command{Use: "ghost", Run: ghost}

func newRunCmd() *cobra.Command {
	return &cobra.Command{Use: "run", RunE: func(cmd *cobra.Command, args []string) error {
		return runTask()
	}}
}

func cancelTask(cmd *cobra.Command, args []string) {}
func ghost(cmd *cobra.Command, args []string)      {}
func runTask() error                               { return nil }
