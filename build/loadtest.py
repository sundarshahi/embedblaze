"""Load scenarios for a running embedblaze (stdlib only). Prints one JSON line.

  URL=http://127.0.0.1:8869 TOKEN=... python3 -I build/loadtest.py max|backfill|storm [seconds]

  max       4 clients at once, each sending 64-text passage batches of 512+ tokens (the largest the contract allows)
  backfill  one client sending 32-passage batches of 10-400 mixed English/Devanagari words, one after the other
  storm     the backfill, plus 4 clients sending one-text queries as fast as answered (2 s client timeout, as the
            callers use); reports query latency percentiles and how many would have fallen back
  during    the backfill, plus one client asking a query every 200 ms (a busy search box)
"""
import json, os, random, sys, threading, time, urllib.error, urllib.request

URL, TOKEN = os.environ["URL"], os.environ["TOKEN"]
MODE = sys.argv[1]
SECONDS = float(sys.argv[2]) if len(sys.argv) > 2 else 120
WORDS = ("attendance leave salary branch report invoice customer pipeline deal contact export import chat widget "
         "कर्मचारी हाजिरी बिदा तलब शाखा विवरण मासिक रूपमा पठाइन्छ ग्राहक सम्झौता").split()
QUERIES = ["how do I take time off", "बिदा कसरी लिने?", "talab pachi kaha download garne", "exportar a csv",
           "reset my password", "हाजिरी कसरी गर्ने"]
lock = threading.Lock()
codes, q_ms, batch_ms = {}, [], []
stop_at = time.time() + SECONDS


def call(kind, texts, timeout):
    body = json.dumps({"kind": kind, "texts": texts}, ensure_ascii=False).encode()
    req = urllib.request.Request(URL + "/v1/embed", body, {"Authorization": "Bearer " + TOKEN,
                                                          "Content-Type": "application/json"})
    t = time.perf_counter()
    try:
        urllib.request.urlopen(req, timeout=timeout).read()
        code = 200
    except urllib.error.HTTPError as e:
        code = e.code
    except Exception:
        code = "timeout/error"
    ms = (time.perf_counter() - t) * 1000
    with lock:
        codes[f"{kind}:{code}"] = codes.get(f"{kind}:{code}", 0) + 1
    return code, ms


def backfill(seed):
    rnd = random.Random(seed)
    while time.time() < stop_at:
        texts = [" ".join(rnd.choice(WORDS) for _ in range(rnd.randint(10, 400))) for _ in range(32)]
        code, ms = call("passage", texts, 60)
        if code == 200:
            batch_ms.append(ms)


def max_batches(i):
    rnd = random.Random(i)
    while time.time() < stop_at:
        texts = [" ".join(rnd.choice(WORDS) for _ in range(520)) for _ in range(64)]  # 600+ tokens: cut at 512
        code, ms = call("passage", texts, 120)
        if code == 200:
            batch_ms.append(ms)


def queries(i, pause=0.0):
    n = 0
    while time.time() < stop_at:
        time.sleep(pause)
        code, ms = call("query", [f"{QUERIES[(i + n) % len(QUERIES)]} {n}"], 2)
        n += 1
        if code == 200:
            q_ms.append(ms)
        else:
            time.sleep(0.1)  # the caller fell back to keywords; its next question comes later


def pct(xs, p):
    xs = sorted(xs)
    return round(xs[min(len(xs) - 1, int(len(xs) * p))], 1) if xs else None


workers = {"max": [(max_batches, i) for i in range(4)],
           "backfill": [(backfill, 7)],
           "storm": [(backfill, 7)] + [(queries, i) for i in range(4)],
           "during": [(backfill, 7), (lambda i: queries(i, 0.2), 0)]}[MODE]
threads = [threading.Thread(target=f, args=(a,)) for f, a in workers]
t0 = time.time()
[t.start() for t in threads]
[t.join() for t in threads]
out = {"mode": MODE, "wall_s": round(time.time() - t0), "codes": codes,
       "batch_ms_p50": pct(batch_ms, 0.5), "batch_ms_max": round(max(batch_ms), 1) if batch_ms else None}
if q_ms:
    out.update(query_ms_p50=pct(q_ms, 0.5), query_ms_p95=pct(q_ms, 0.95), query_ms_p99=pct(q_ms, 0.99),
               query_ms_max=round(max(q_ms), 1))
print(json.dumps(out))
