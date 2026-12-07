import hashlib
import hmac
import secrets
import time

from fastapi import APIRouter, Form, Request
from fastapi.responses import JSONResponse, RedirectResponse

from . import config
from .config import SESSION_COOKIE, templates

router = APIRouter()


async def static_cache(request: Request, call_next):
    response = await call_next(request)
    if request.url.path.startswith("/static/"):
        response.headers["Cache-Control"] = "public, max-age=31536000, immutable"
    return response


def make_token(nonce: str, expires: int) -> str:
    sig = hmac.new(config.PASSWORD.encode(), f"{expires}|{nonce}".encode(), hashlib.sha256).hexdigest()
    return f"{expires}|{nonce}|{sig}"


def check_token(token: str) -> bool:
    try:
        expires, nonce, sig = token.split("|")
        if time.time() > int(expires):
            return False
    except ValueError:
        return False
    return hmac.compare_digest(make_token(nonce, int(expires)), token)


async def auth(request: Request, call_next):
    path = request.url.path
    if path.startswith("/api/plugin/"):
        sent = request.headers.get("X-API-Key", "")
        if config.PLUGIN_TOKEN and not hmac.compare_digest(sent.encode(), config.PLUGIN_TOKEN.encode()):
            return JSONResponse({"error": "Invalid plugin token"}, status_code=401)
    elif config.PASSWORD and path != "/login" and not path.startswith("/static/"):
        token = request.cookies.get(SESSION_COOKIE, "")
        if not check_token(token):
            return RedirectResponse("/login", 303)
    return await call_next(request)


@router.get("/login")
def login_form(request: Request):
    return templates.TemplateResponse(request, "login.html", {"error": request.query_params.get("error")})


@router.post("/login")
def login(request: Request, password: str = Form("")):
    if not secrets.compare_digest(password, config.PASSWORD or ""):
        return RedirectResponse("/login?error=Wrong+password", 303)
    expires = int(time.time()) + 30 * 86400
    token = make_token(secrets.token_hex(16), expires)
    res = RedirectResponse("/", 303)
    res.set_cookie(SESSION_COOKIE, token, max_age=30 * 86400, httponly=True, samesite="lax")
    return res


@router.post("/logout")
def logout():
    res = RedirectResponse("/login", 303)
    res.delete_cookie(SESSION_COOKIE)
    return res
