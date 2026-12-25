from fastapi import APIRouter, Depends

from app import articles

router = APIRouter()
router.include_router(articles.router, prefix="/articles", dependencies=[Depends(articles.user)])
