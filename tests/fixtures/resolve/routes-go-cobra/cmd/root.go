package cmd

import "github.com/spf13/cobra"

var rootCmd = &cobra.Command{Use: "shop", PersistentPreRunE: loadConfig}

func Execute() { rootCmd.Execute() }

func loadConfig(cmd *cobra.Command, args []string) error { return nil }
