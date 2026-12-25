from fastapi import APIRouter, Depends

router = APIRouter()
spare = APIRouter()


def user():
    return None


def owner(current=Depends(user)):
    return current


@router.delete("/{slug}", dependencies=[Depends(owner)])
async def delete_article(slug: str):
    return None


@spare.get("/ghost")
async def ghost():
    return None
