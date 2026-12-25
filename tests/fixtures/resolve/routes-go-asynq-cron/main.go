package main

import (
	"context"

	"github.com/hibiken/asynq"
	"github.com/robfig/cron/v3"
)

func main() {
	mux := asynq.NewServeMux()
	mux.HandleFunc(TypeEmail, sendEmail)
	c := cron.New()
	c.AddFunc("0 3 * * *", cleanup)
	c.Start()
	client := asynq.NewClient(asynq.RedisClientOpt{})
	client.Enqueue(asynq.NewTask(TypeEmail, nil))
}

func sendEmail(ctx context.Context, t *asynq.Task) error { return nil }
func cleanup()                                           {}
