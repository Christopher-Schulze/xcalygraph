Rails.application.routes.draw do
  root "home#index"
  scope :api do
    resources :articles, param: :slug, only: [:show] do
      resource :favorite, only: [:create, :destroy]
      get :feed, on: :collection
    end
  end
  namespace :admin do
    resources :users, only: :index
  end
  # get "old" => "home#old"
end
