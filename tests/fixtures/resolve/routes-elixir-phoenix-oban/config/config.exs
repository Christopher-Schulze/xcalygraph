import Config

config :shop, Oban,
  queues: [mail: 5],
  plugins: [{Oban.Plugins.Cron, crontab: [{"0 3 * * *", Shop.Mailer}]}]
