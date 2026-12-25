from fastapi import APIRouter, FastAPI

app = FastAPI()
router = APIRouter(prefix="/api")


@router.get("/users/me")
def me():
    return {}


@router.get("/users/{user_id}")
def show(user_id: int):
    return {}


@router.get("/{rest:path}")
def anything(rest: str):
    return {}


app.include_router(router)
