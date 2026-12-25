using System.CommandLine;
using Hangfire;

namespace Shop;

public static class Program
{
    public static int Main(string[] args)
    {
        var root = new RootCommand("shop");
        var task = new Command("task");
        var cancel = new Command("cancel");
        cancel.SetAction(result => Jobs.Cancel());
        task.Subcommands.Add(cancel);
        root.Subcommands.Add(task);
        var ghost = new Command("ghost");
        RecurringJob.AddOrUpdate("cleanup", () => Jobs.Cleanup(), "0 3 * * *");
        RecurringJob.AddOrUpdate<Mailer>("mail", mailer => mailer.Send(), Cron.Daily);
        BackgroundJob.Enqueue(() => Jobs.Cancel());
        return root.Parse(args).Invoke();
    }
}

public static class Jobs
{
    public static void Cancel() { }
    public static void Cleanup() { }
}

public class Mailer { public void Send() { } }
