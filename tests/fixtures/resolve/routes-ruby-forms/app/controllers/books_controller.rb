class BooksController < ApplicationController
  before_action :auth, except: %i[index show]

  def index; end
  def show; end
  def read; end
  def preview; end

  private

  def auth; end
end
