"""VCB sidecar: self-hosted captcha solver + browser-TLS relay to digiapp.vietcombank.com.vn.

- POST /resolver (form `body`=base64 image) -> "OK|12345"  (contract of CaptchaSolverService)
- GET  /captcha/<token>                      -> "OK|12345"  (fetch VCB captcha via Chrome TLS, then solve)
- POST /relay  {"path": "/bank-service/...", "headers": {...}, "json": {...}} -> upstream response as-is
"""

import base64
import os
import re
from pathlib import Path

import cv2
import numpy as np
import onnxruntime as ort
from curl_cffi import requests
from flask import Flask, Response, jsonify, request

VCB_API = "https://digiapp.vietcombank.com.vn"
IMPERSONATE = os.getenv("VCB_IMPERSONATE", "chrome")
TIMEOUT = float(os.getenv("VCB_TIMEOUT_SEC", "30"))
# Only these headers are forwarded; anything else (Host, Cookie, ...) is dropped.
FORWARD_HEADERS = {"x-request-id", "x-channel", "x-lim-id", "user-agent", "accept-language"}

MODEL = ort.InferenceSession(
    str(Path(__file__).resolve().parent / "model" / "captcha_model.onnx"),
    providers=["CPUExecutionProvider"],
)
INPUT_NAME = MODEL.get_inputs()[0].name

app = Flask(__name__)


def solve(image_bytes: bytes) -> str:
    image = cv2.imdecode(np.frombuffer(image_bytes, dtype=np.uint8), cv2.IMREAD_GRAYSCALE)
    if image is None:
        raise ValueError("invalid image")
    image = cv2.resize(image, (160, 60)).astype(np.float32) / 255.0
    pred = MODEL.run(None, {INPUT_NAME: image.T[np.newaxis, :, :, np.newaxis]})[0]
    # Greedy CTC decode: classes 2..11 are digits 0..9, the rest are blank/padding.
    out, prev = [], -1
    for idx in pred[0].argmax(axis=-1):
        idx = int(idx)
        if idx != prev and 2 <= idx <= 11:
            out.append(str(idx - 2))
        prev = idx
    return "".join(out)[:5]


def session() -> requests.Session:
    return requests.Session(impersonate=IMPERSONATE, timeout=TIMEOUT)


@app.get("/health")
def health():
    return jsonify(ok=True)


@app.post("/resolver")
def resolver():
    try:
        text = solve(base64.b64decode(request.form.get("body", ""), validate=True))
    except Exception as e:  # noqa: BLE001 - caller only understands OK|... / error text
        return f"ERROR|{e}", 400
    return f"OK|{text}" if len(text) == 5 else f"ERROR|bad length {text!r}"


@app.get("/captcha/<token>")
def captcha(token: str):
    if not re.fullmatch(r"[0-9a-fA-F-]{8,64}", token):
        return "ERROR|bad token", 400
    with session() as s:
        r = s.get(
            f"{VCB_API}/utility-service/v2/captcha/MASS/{token}",
            headers={"Referer": "https://vcbdigibank.vietcombank.com.vn/"},
        )
    if r.status_code != 200:
        return f"ERROR|upstream {r.status_code}", 502
    text = solve(r.content)
    return f"OK|{text}" if len(text) == 5 else f"ERROR|bad length {text!r}"


@app.post("/relay")
def relay():
    data = request.get_json(silent=True) or {}
    path = data.get("path", "")
    # Fixed host + path whitelist: never an open proxy.
    if not re.fullmatch(r"/[\w\-/]+", path) or ".." in path:
        return jsonify(error="bad path"), 400
    headers = {k: v for k, v in (data.get("headers") or {}).items() if k.lower() in FORWARD_HEADERS}
    headers.update(
        {
            "Accept": "application/json, text/plain, */*",
            "Content-Type": "application/json",
            "Origin": "https://vcbdigibank.vietcombank.com.vn",
            "Referer": "https://vcbdigibank.vietcombank.com.vn/",
        }
    )
    with session() as s:
        r = s.post(VCB_API + path, json=data.get("json"), headers=headers)
    return Response(r.content, status=r.status_code, content_type=r.headers.get("content-type", "application/json"))


if __name__ == "__main__":
    app.run(host="0.0.0.0", port=int(os.getenv("PORT", "8000")))
