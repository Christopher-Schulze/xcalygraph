package demo;

import picocli.CommandLine;
import picocli.CommandLine.Command;

@Command(name = "shop", subcommands = {Cancel.class})
public class Shop {
    public static void main(String[] args) { new CommandLine(new Shop()).execute(args); }

    @Command(name = "report")
    void report() {}
}
