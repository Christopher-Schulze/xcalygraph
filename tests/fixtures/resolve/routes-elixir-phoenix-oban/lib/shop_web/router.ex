defmodule ShopWeb.Router do
  use ShopWeb, :router

  pipeline :api do
    plug ShopWeb.Auth
  end

  scope "/api", ShopWeb do
    pipe_through :api

    resources "/orders", OrderController, only: [:show] do
      post "/cancel", OrderController, :cancel
    end

    live "/board", BoardLive
  end

  forward "/jobs", ShopWeb.Jobs
end
