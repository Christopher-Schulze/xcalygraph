defmodule ShopWeb.Router do
  use Phoenix.Router

  scope "/", ShopWeb do
    resources "/profile", ProfileController, singleton: true, only: [:show, :edit]
  end
end

defmodule ShopWeb.ProfileController do
  def show(conn, _), do: conn
  def edit(conn, _), do: conn
end
