require 'thor'

class Tasks < Thor
  desc 'cancel ID', 'Cancel'
  def cancel(id); end
end

class Shop < Thor
  desc 'task SUB', 'Tasks'
  subcommand 'task', Tasks

  no_commands do
    def helper; end
  end
end

Shop.start(ARGV)
