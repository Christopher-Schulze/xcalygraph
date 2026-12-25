from django.urls import include, path

urlpatterns = [path("api-one/", include("users.urls"))]
