#!/usr/bin/env python3
"""Serve one inert SVG over loopback for a short-lived browser preview."""

from __future__ import annotations

import argparse
import ipaddress
import os
import re
import secrets
import stat
import sys
import threading
import xml.etree.ElementTree as ET
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

MAX_BYTES = 8 * 1024 * 1024
SVG_NS = "http://www.w3.org/2000/svg"
ALLOWED_TAGS = {
    "svg", "title", "desc", "g", "rect", "circle", "ellipse", "line",
    "polyline", "polygon", "path", "text", "tspan", "defs", "linearGradient",
    "radialGradient", "stop", "pattern", "filter", "feGaussianBlur", "style",
}
ALLOWED_ATTRS = {
    "xmlns", "viewBox", "width", "height", "version", "role", "aria-label",
    "aria-labelledby", "id", "class", "filter", "offset", "stop-color",
    "stop-opacity", "gradientUnits", "gradientTransform", "gradientUnits",
    "patternUnits", "patternContentUnits", "filterUnits", "stdDeviation",
    "focusable", "preserveAspectRatio", "x", "y", "x1", "x2", "y1", "y2",
    "cx", "cy", "r", "rx", "ry", "d", "points", "fill", "fill-opacity",
    "fill-rule", "stroke", "stroke-width", "stroke-linecap", "stroke-linejoin",
    "stroke-opacity", "opacity", "transform", "font-family", "font-size", "style",
    "font-weight", "font-style", "text-anchor", "dominant-baseline",
    "alignment-baseline", "letter-spacing", "word-spacing", "vector-effect",
    "clip-path", "mask", "marker", "marker-start", "marker-mid", "marker-end",
}
PAINT_REFERENCE_ATTRS = {
    "fill", "stroke", "filter", "clip-path", "mask", "marker", "marker-start",
    "marker-mid", "marker-end",
}
LOCAL_URL = re.compile(r"url\(#([A-Za-z_][A-Za-z0-9_.:-]*)\)", re.IGNORECASE)
URL_FUNCTION = re.compile(r"url\s*\(", re.IGNORECASE)
CSS_FORBIDDEN = re.compile(
    r"(?:@import|expression\s*\(|-moz-binding|behavior\s*:|"
    r"image-set\s*\(|image\s*\(|paint\s*\(|element\s*\(|src\s*\()",
    re.IGNORECASE,
)


def validate_css(value: str, identifiers: set[str], *, allow_local_urls: bool) -> None:
    if "\\" in value:
        raise ValueError("CSS escapes are not accepted")
    if CSS_FORBIDDEN.search(value):
        raise ValueError("Active or resource-loading CSS is not accepted")

    def check_url(match: re.Match[str]) -> str:
        if not allow_local_urls:
            raise ValueError("Stylesheets cannot reference external resources")
        full = LOCAL_URL.match(value, match.start())
        if full is None:
            raise ValueError("Only local fragment URLs are accepted in SVG paint attributes")
        if full.group(1) not in identifiers:
            raise ValueError("SVG paint references must target an existing local definition")
        return full.group(0)

    for match in URL_FUNCTION.finditer(value):
        check_url(match)


def load_static_svg(raw_path: str) -> bytes:
    path = Path(raw_path).expanduser()
    if not path.is_absolute():
        raise ValueError("SVG path must be absolute")
    if path.is_symlink():
        raise ValueError("SVG symlinks are not accepted")

    flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0)
    fd = os.open(path, flags)
    try:
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode):
            raise ValueError("SVG path must be a regular file")
        if info.st_size <= 0 or info.st_size > MAX_BYTES:
            raise ValueError(f"SVG size must be between 1 byte and {MAX_BYTES} bytes")
        with os.fdopen(fd, "rb", closefd=False) as source:
            payload = source.read(MAX_BYTES + 1)
    finally:
        os.close(fd)
    if len(payload) > MAX_BYTES:
        raise ValueError("SVG exceeds the size limit")
    lowered = payload.lower()
    if b"<!doctype" in lowered or b"<!entity" in lowered:
        raise ValueError("SVG document types and entities are not accepted")

    try:
        root = ET.fromstring(payload)
    except ET.ParseError as exc:
        raise ValueError(f"Invalid SVG XML: {exc}") from exc
    if root.tag != f"{{{SVG_NS}}}svg":
        raise ValueError("Root element must be an SVG-namespace <svg>")

    identifiers = {
        element.attrib["id"]
        for element in root.iter()
        if "id" in element.attrib
    }
    for element in root.iter():
        if element.tag.startswith("{"):
            namespace, _, local_name = element.tag[1:].partition("}")
            if namespace != SVG_NS:
                raise ValueError("Only SVG namespace elements are accepted")
        else:
            local_name = element.tag
        if local_name not in ALLOWED_TAGS:
            raise ValueError(f"Unsupported SVG element: {local_name}")
        for raw_name, value in element.attrib.items():
            name = raw_name.rsplit("}", 1)[-1]
            if raw_name.startswith("{") or name not in ALLOWED_ATTRS:
                raise ValueError(f"Unsupported SVG attribute: {name}")
            normalized = value.strip().lower()
            if name in PAINT_REFERENCE_ATTRS:
                validate_css(value, identifiers, allow_local_urls=True)
            if name == "style":
                validate_css(value, identifiers, allow_local_urls=True)
        if local_name == "style":
            validate_css("".join(element.itertext()), identifiers, allow_local_urls=True)
    return payload


class PreviewServer(ThreadingHTTPServer):
    daemon_threads = True
    allow_reuse_address = False


def serve(payload: bytes, ttl_seconds: int) -> None:
    route = "/" + secrets.token_urlsafe(32)

    class Handler(BaseHTTPRequestHandler):
        def do_GET(self) -> None:  # noqa: N802 - stdlib HTTP handler API
            try:
                client = ipaddress.ip_address(self.client_address[0])
            except ValueError:
                self.send_error(403)
                return
            if not client.is_loopback:
                self.send_error(403)
                return
            if self.path != route:
                self.send_error(404)
                return
            self.send_response(200)
            self.send_header("Content-Type", "image/svg+xml; charset=utf-8")
            self.send_header("Content-Length", str(len(payload)))
            self.send_header("Cache-Control", "no-store, no-cache, must-revalidate, max-age=0")
            self.send_header("Pragma", "no-cache")
            self.send_header("X-Content-Type-Options", "nosniff")
            self.send_header("Referrer-Policy", "no-referrer")
            self.send_header(
                "Content-Security-Policy",
                "default-src 'none'; script-src 'none'; object-src 'none'; "
                "connect-src 'none'; img-src 'none'; font-src 'none'; media-src 'none'; "
                "frame-src 'none'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'; "
                "style-src 'unsafe-inline'; sandbox",
            )
            self.end_headers()
            self.wfile.write(payload)

        def log_message(self, _format: str, *_args: object) -> None:
            return

    server = PreviewServer(("127.0.0.1", 0), Handler)
    timer = threading.Timer(ttl_seconds, server.shutdown)
    timer.daemon = True
    try:
        host, port = server.server_address
        print(f"Preview ready for {ttl_seconds}s: http://{host}:{port}{route}", flush=True)
        timer.start()
        server.serve_forever(poll_interval=0.1)
    except KeyboardInterrupt:
        print("Preview stopped.", file=sys.stderr)
    finally:
        timer.cancel()
        server.server_close()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("svg", help="absolute path to one saved SVG file")
    parser.add_argument("--ttl-seconds", type=int, default=900, help="bounded preview lifetime (60–3600 seconds; default: 900)")
    args = parser.parse_args()
    if args.ttl_seconds < 60 or args.ttl_seconds > 3600:
        parser.error("--ttl-seconds must be between 60 and 3600")
    try:
        payload = load_static_svg(args.svg)
    except (OSError, ValueError) as exc:
        print(f"Cannot preview SVG: {exc}", file=sys.stderr)
        return 2
    serve(payload, args.ttl_seconds)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
