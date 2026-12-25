package demo;

import jakarta.ws.rs.*;

@Path("orders")
public class OrderResource {
    @GET
    @Path("/{id}")
    public String show(@PathParam("id") String id) { return id; }

    @POST
    public void create() {}

    @Path("/{id}/lines")
    public LineResource lines() { return new LineResource(); }
}
