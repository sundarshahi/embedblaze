"""18 multilingual queries against 10 passages (en, ne, romanised ne, hi, es, fr, de): top-1 and MRR, from a running
embedblaze, and optionally (--fp32) from the fp32 reference (sentence-transformers, needs torch).

  URL=http://127.0.0.1:8869 TOKEN=... python3 build/eval_retrieval.py [--fp32]
"""
import json, sys, os, urllib.request, numpy as np
P = [
 "How to apply for leave: open the Leave page, choose the leave type and dates, then submit it for your manager's approval.",
 "Salary slips are published every month. Download your payslip as a PDF from the Payroll section.",
 "Attendance: check in and check out with the mobile app or the fingerprint device at your branch.",
 "To reset your password, click 'Forgot password' on the sign-in screen and follow the emailed link.",
 "Overtime is paid at 1.5 times the normal hourly wage, as set by the Labour Act.",
 "Add a contact: go to Contacts, click New, and fill in the name, email and phone number.",
 "Export your deals to a CSV file from the Deals list using the Export button.",
 "Install the chat widget on your website by pasting the snippet just before the closing body tag.",
 "श्रम ऐन अनुसार ओभरटाइम कामको पारिश्रमिक सामान्य प्रतिघण्टा ज्यालाको डेढ गुणा हुन्छ।",
 "बिदाको लागि निवेदन दिन बिदा पृष्ठमा जानुहोस्, बिदाको प्रकार र मिति छान्नुहोस्, अनि म्यानेजरको स्वीकृतिका लागि पठाउनुहोस्।",
]
Q = [  # (lang, query, set of correct passage idx)
 ("en","how do I take time off",{0,9}),("en","where is my pay stub",{1}),("en","I can't log in, forgot my login",{3}),
 ("en","extra hours pay rate",{4,8}),("en","put a chatbot on my site",{7}),
 ("ne","बिदा कसरी लिने?",{0,9}),("ne","मेरो तलब पर्ची कहाँ पाउने",{1}),("ne","हाजिरी कसरी गर्ने",{2}),("ne","ओभरटाइमको दर कति हो",{4,8}),
 ("ne-rom","bida kasari line",{0,9}),("ne-rom","talab pachi kaha download garne",{1}),("ne-rom","hajiri kasari garne",{2}),
 ("hi","छुट्टी के लिए आवेदन कैसे करें",{0,9}),("hi","पासवर्ड भूल गया",{3}),("hi","ओवरटाइम का भुगतान कितना",{4,8}),
 ("es","exportar negocios a csv",{6}),("fr","ajouter un nouveau contact",{5}),("de","Chat-Widget auf der Webseite einbauen",{7}),
]

def ours(kind, texts):
    req = urllib.request.Request(os.environ["URL"] + "/v1/embed", data=json.dumps({"kind": kind, "texts": texts}).encode(),
        headers={"Authorization": "Bearer " + os.environ["TOKEN"], "Content-Type": "application/json"})
    return np.array(json.load(urllib.request.urlopen(req))["vectors"])
def fp32():
    from sentence_transformers import SentenceTransformer
    m = SentenceTransformer("intfloat/multilingual-e5-small", revision="614241f622f53c4eeff9890bdc4f31cfecc418b3", device="cpu")
    return lambda kind, texts: m.encode([("query: " if kind == "query" else "passage: ") + t for t in texts], normalize_embeddings=True)
for name, enc in [("embedblaze", ours), ("fp32 sentence-transformers", fp32() if "--fp32" in sys.argv else None)]:
    if enc is None: continue
    pv = enc("passage", P); ranks = {}
    qv = enc("query", [q for _, q, _ in Q])
    for (lang, q, gold), v in zip(Q, qv):
        order = list(np.argsort(-(pv @ v))); ranks.setdefault(lang, []).append(min(order.index(g) for g in gold) + 1)
    allr = [r for v in ranks.values() for r in v]
    print(name, json.dumps({"top1": f"{sum(r == 1 for r in allr)}/{len(allr)}", "mrr": round(float(np.mean([1 / r for r in allr])), 3), "ranks": ranks}, ensure_ascii=False))
