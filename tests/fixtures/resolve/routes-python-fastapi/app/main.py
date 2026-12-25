from fastapi import Depends, FastAPI

from app.api import router

app = FastAPI()
app.include_router(router, prefix="/api")


@app.middleware("http")
async def timing(request, call_next):
    return await call_next(request)
