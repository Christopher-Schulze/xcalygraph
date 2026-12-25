require 'sinatra/base'

class Api < Sinatra::Base
  before { authenticate }

  get '/orders/:id' do
    show_order(params[:id])
  end

  def authenticate; end
  def show_order(id); end
end

class Client
  def load(http)
    http.get '/orders/1'
  end
end
