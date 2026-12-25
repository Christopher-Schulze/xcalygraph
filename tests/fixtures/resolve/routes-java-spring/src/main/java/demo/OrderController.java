package demo;

import org.springframework.scheduling.annotation.Scheduled;
import org.springframework.web.bind.annotation.*;

@RestController
@RequestMapping(Api.ROOT + "/orders")
public class OrderController {
    @GetMapping({"/{id}", "/by-id/{id}"})
    public String show(@PathVariable String id) { return id; }

    @RequestMapping(path = "{id}", method = RequestMethod.DELETE)
    public void remove(@PathVariable String id) {}

    @PostMapping
    public void create() {}

    @Scheduled(cron = "0 0 3 * * *")
    void cleanup() {}

    @Transactional
    public void helper() {}
}
