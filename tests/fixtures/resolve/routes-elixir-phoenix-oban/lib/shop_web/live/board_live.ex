defmodule ShopWeb.BoardLive do
  use ShopWeb, :live_view

  def mount(_params, _session, socket), do: {:ok, socket}
end
