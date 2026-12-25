package demo;

import io.micronaut.http.annotation.*;
import io.micronaut.scheduling.annotation.Scheduled;

@Controller("/orders")
public class OrderController {
    @Get("/{id}")
    public String show(String id) { return id; }

    @Delete(uri = "/{id}")
    public void remove(String id) {}

    @Scheduled(fixedDelay = "10s")
    void poll() {}
}
