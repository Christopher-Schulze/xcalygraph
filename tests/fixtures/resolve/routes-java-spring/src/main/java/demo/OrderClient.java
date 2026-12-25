package demo;

import org.springframework.cloud.openfeign.FeignClient;
import org.springframework.web.bind.annotation.GetMapping;

@FeignClient(name = "orders")
public interface OrderClient {
    @GetMapping("/api/orders/{id}")
    String show(String id);
}
