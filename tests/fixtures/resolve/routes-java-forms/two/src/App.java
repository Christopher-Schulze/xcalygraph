package two;

import jakarta.ws.rs.ApplicationPath;
import jakarta.ws.rs.GET;
import jakarta.ws.rs.Path;
import jakarta.ws.rs.core.Application;

@ApplicationPath("/two")
public class App extends Application {}

@Path("/things")
class Things {
    @GET
    public String list() { return ""; }
}
