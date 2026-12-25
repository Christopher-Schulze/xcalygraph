package one;

import retrofit2.http.GET;
import retrofit2.http.Path;

interface Client {
    @GET("users/{id}")
    Call<String> user(@Path("id") String id);
}
