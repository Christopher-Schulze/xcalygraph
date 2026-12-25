from django.urls import include, path, re_path
from rest_framework.routers import DefaultRouter

from . import views

router = DefaultRouter()
router.register("articles", views.ArticleViewSet)

urlpatterns = [
    path("", include(router.urls)),
    path("feed/", views.Feed.as_view()),
    re_path(r"^tags/(?P<name>\w+)$", views.tag),
    # path("old/", views.old),
]
