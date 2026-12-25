package demo;

import picocli.CommandLine.Command;

@Command(name = "cancel", aliases = "stop")
public class Cancel implements Runnable {
    public void run() {}
}
