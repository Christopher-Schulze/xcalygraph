Rails.application.routes.draw do
  resources :books, param: :slug, except: %i[new edit create update destroy] do
    member { get :read }
    get 'preview'
    resources :pages, only: %w(index)
  end
  match '/any', to: 'books#index', via: :all
end
