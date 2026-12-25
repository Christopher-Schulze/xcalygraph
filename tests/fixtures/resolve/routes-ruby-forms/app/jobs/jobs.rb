class ApplicationJob < ActiveJob::Base
end

module Billing
  class SyncJob < ApplicationJob
    def perform; end
  end
end

module Search
  class SyncJob < ApplicationJob
    def perform; end
  end
end

def start
  Billing::SyncJob.perform_later
  SyncJob.perform_later
end
