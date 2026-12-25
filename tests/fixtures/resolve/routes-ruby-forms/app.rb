require 'sinatra/base'
require 'sinatra/namespace'

class Api < Sinatra::Base
  register Sinatra::Namespace

  namespace '/api' do
    get('/users') { list }
  end
  get('/health') { list }

  def list; end
end
