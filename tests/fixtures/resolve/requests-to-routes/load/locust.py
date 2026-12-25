import random


def browse(client):
    client.get("/products/" + random.choice([1, 2]))


def add(client):
    client.post("/cart", {"id": 1})
    client.post("/unknown", {"id": 1})
