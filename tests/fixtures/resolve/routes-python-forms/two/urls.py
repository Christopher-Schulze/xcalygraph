from django.urls import include, path

urlpatterns = [path("api-two/", include("users.urls"))]
