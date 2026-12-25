defmodule ShopWeb.OrderController do
  use ShopWeb, :controller

  def show(conn, _params), do: conn
  def cancel(conn, _params), do: conn
  def helper(conn), do: conn
end
