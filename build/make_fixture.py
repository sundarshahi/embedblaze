# Generates tests/fixtures/parity.json for embedblaze: HF fast-tokenizer ids and fp32 sentence-transformers vectors.
import json, sys
from transformers import AutoTokenizer
from sentence_transformers import SentenceTransformer
REV = "614241f622f53c4eeff9890bdc4f31cfecc418b3"
long_en = " ".join(["The quarterly report covers revenue, hiring, attendance and leave balances for every branch."] * 60)
long_ne = " ".join(["कर्मचारीको हाजिरी, बिदा र तलबको विवरण प्रत्येक शाखाबाट मासिक रूपमा पठाइन्छ।"] * 40)
cases = [
 ("query", "how do I take time off"),
 ("passage", "How to apply for leave: open the Leave page, choose the leave type and dates, then submit it for your manager's approval."),
 ("query", "बिदा कसरी लिने?"),
 ("passage", "श्रम ऐन अनुसार ओभरटाइम कामको पारिश्रमिक सामान्य प्रतिघण्टा ज्यालाको डेढ गुणा हुन्छ।"),
 ("query", "छुट्टी के लिए आवेदन कैसे करें"),
 ("passage", "पासवर्ड भूल जाने पर साइन-इन स्क्रीन पर 'पासवर्ड भूल गए' पर क्लिक करें।"),
 ("query", "bida kasari line"),
 ("query", "talab pachi kaha download garne"),
 ("query", "exportar negocios a csv"),
 ("passage", "Para restablecer tu contraseña, haz clic en «¿Olvidaste tu contraseña?» y sigue el enlace del correo."),
 ("query", "ajouter un nouveau contact"),
 ("query", "Chat-Widget auf der Webseite einbauen"),
 ("passage", "Exportação de negócios para CSV: use o botão Exportar na lista."),
 ("query", "給与明細はどこでダウンロードできますか"),
 ("passage", "勤怠は、モバイルアプリまたは支店の指紋認証端末で打刻してください。"),
 ("query", "🎉 party time 👍🏽 👨‍👩‍👧"),
 ("query", ""),
 ("passage", " "),
 ("query", "   leading   and   many    spaces   "),
 ("query", "\ttabs\nnewlines\r\nand nbsp"),
 ("query", "ｆｕｌｌ－ｗｉｄｔｈ ＡＢＣ １２３ ﬁ ligature Ⅻ ①"),
 ("query", "é café Å ñ"),
 ("query", "zero​width‍joiner﻿bom"),
 ("query", "literal <s> and </s> and <unk> and <pad> and <mask> tokens"),
 ("query", "<s>"),
 ("query", "مرحبا بالعالم"),
 ("query", "中文搜索测试"),
 ("query", "x"),
 ("query", "\u0000\u0001 control \u007f chars"),
 ("passage", "𝔘𝔫𝔦𝔠𝔬𝔡𝔢 𝕞𝕒𝕥𝕙 and ancient 𓀀 glyphs"),
 ("passage", long_en),
 ("passage", long_ne),
]
tok = AutoTokenizer.from_pretrained("intfloat/multilingual-e5-small", revision=REV)
assert tok.is_fast
model = SentenceTransformer("intfloat/multilingual-e5-small", revision=REV, device="cpu")
model.max_seq_length = 512
out = []
texts = [("query: " if k == "query" else "passage: ") + t for k, t in cases]
vecs = model.encode(texts, normalize_embeddings=True, batch_size=8, convert_to_numpy=True)
for (k, t), full, v in zip(cases, texts, vecs):
    ids = tok(full, truncation=True, max_length=512)["input_ids"]
    st_ids = model.tokenize([full])["input_ids"][0].tolist()
    assert ids == st_ids, (t[:40], ids[:10], st_ids[:10])
    out.append({"kind": k, "text": t, "ids": ids, "vector": [float(x) for x in v]})
json.dump({"model": "intfloat/multilingual-e5-small@" + REV, "tokenizer": "transformers fast (tokenizer.json)", "cases": out}, open(sys.argv[1], "w"), ensure_ascii=False)
print(len(out), "cases", [len(c["ids"]) for c in out])
