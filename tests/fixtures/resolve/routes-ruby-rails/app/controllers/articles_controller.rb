class ArticlesController < ApplicationController
  before_action :authenticate!, except: [:show]

  def show; end
  def feed; end

  private

  def authenticate!; end
end
