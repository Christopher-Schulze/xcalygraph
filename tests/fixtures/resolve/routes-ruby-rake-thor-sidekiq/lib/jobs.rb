class CleanJob
  include Sidekiq::Job
  sidekiq_options queue: 'low'

  def perform(days); end
end

def signup
  CleanJob.perform_async(3)
end
