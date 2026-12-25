package demo;

import picocli.CommandLine.Command;

@Command(name = "ghost")
public class Ghost implements Runnable {
    public void run() {}
}
