from fastapi.testclient import TestClient

from app import app

client = TestClient(app)


def test_me():
    assert client.get("/api/users/me")


def test_show():
    assert client.get(f"/api/users/{1}")


def test_other_words():
    cache = {}
    cache.get("/etc/hosts")
