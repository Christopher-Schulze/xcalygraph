from django.contrib.auth.decorators import login_required
from rest_framework import viewsets
from rest_framework.decorators import action
from rest_framework.views import APIView


class Feed(APIView):
    def get(self, request):
        return None

    def helper(self):
        return None


class ArticleViewSet(viewsets.ModelViewSet):
    def retrieve(self, request, pk=None):
        return None

    @action(detail=True, methods=["post"])
    def favorite(self, request, pk=None):
        return None


@login_required
def tag(request, name):
    return None


def old(request):
    return None
