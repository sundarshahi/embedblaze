"""Rank three passages against a query. Python 3.8+, standard library only.

  EMBEDBLAZE_TOKEN=... python3 examples/client.py
"""
import json, os, urllib.request

URL = os.environ.get("EMBEDBLAZE_URL", "http://127.0.0.1:8869")


def embed(kind, texts, timeout):
    req = urllib.request.Request(
        URL + "/v1/embed",
        data=json.dumps({"kind": kind, "texts": texts}).encode(),
        headers={"Authorization": "Bearer " + os.environ["EMBEDBLAZE_TOKEN"], "Content-Type": "application/json"},
    )
    with urllib.request.urlopen(req, timeout=timeout) as r:
        return json.load(r)["vectors"]


passages = [
    "To reset your password, click 'Forgot password' on the sign-in screen.",
    "Export your contacts to a CSV file from the Contacts list.",
    "Para cambiar la contraseña, abre Ajustes y elige Seguridad.",
]
p = embed("passage", passages, 60)
q = embed("query", ["I forgot my password"], 2)[0]
for score, text in sorted(((sum(a * b for a, b in zip(q, v)), t) for v, t in zip(p, passages)), reverse=True):
    print(f"{score:.3f}  {text}")
