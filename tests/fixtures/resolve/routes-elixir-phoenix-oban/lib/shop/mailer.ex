defmodule Shop.Mailer do
  use Oban.Worker, queue: :mail

  @impl Oban.Worker
  def perform(%Oban.Job{}), do: :ok

  def enqueue, do: %{} |> new() |> Oban.insert()
end
