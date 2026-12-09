"""Builds the two model files embedblaze loads from intfloat/multilingual-e5-small's fp32 ONNX export:

  body.onnx       the transformer, int8: dynamic quantization of every MatMul (weights per output channel, uint8),
                  except the feed-forward down-projections of layers 3-5, which stay fp32 (they carry the outliers
                  that cost the most accuracy: with them int8 the worst fixture text fell to cosine 0.989 vs fp32,
                  with them fp32 it is 0.996, for 5 MB). Its word-embedding lookup is cut out: it takes the looked-up
                  rows as `word_embeds` (float32 [batch, seq, 384]) beside attention_mask and token_type_ids.
  embeddings.bin  the word-embedding table (250037 x 384) in int8, symmetric per tensor, which the server reads row
                  by row with pread, so it is never held in the process. Header: b"EBZ1", rows u32, dims u32,
                  zero point u32, scale f32 (little-endian), then the rows as uint8 (value = (q - zero point) * scale).

Usage: python -I prepare_model.py model.onnx OUT_DIR
"""
import os
import struct
import sys
import tempfile

import numpy as np
import onnx
from onnx import helper, numpy_helper
from onnxruntime.quantization import QuantType, quantize_dynamic

src, out = sys.argv[1], sys.argv[2]
FP32_MATMULS = [f"/encoder/layer.{i}/output/dense/MatMul" for i in (3, 4, 5)]
TABLE = "embeddings.word_embeddings.weight"
GATHER = "/embeddings/word_embeddings/Gather"

with tempfile.TemporaryDirectory() as tmp:
    q = os.path.join(tmp, "q.onnx")
    os.symlink(os.path.abspath(src), os.path.join(tmp, "src.onnx"))  # the quantizer writes beside its input
    quantize_dynamic(
        os.path.join(tmp, "src.onnx"), q, per_channel=True, weight_type=QuantType.QUInt8, op_types_to_quantize=["MatMul"],
        nodes_to_exclude=FP32_MATMULS,
    )
    m = onnx.load(q)
g = m.graph
init = {i.name: i for i in g.initializer}
gather = next(n for n in g.node if n.name == GATHER)
assert list(gather.input) == [TABLE, "input_ids"]
table = numpy_helper.to_array(init[TABLE]).astype(np.float32)
scale = np.float32(np.abs(table).max() / 127.0)
rows = (np.clip(np.round(table / scale), -127, 127) + 128).astype(np.uint8)
with open(f"{out}/embeddings.bin", "wb") as f:
    f.write(b"EBZ1" + struct.pack("<IIIf", rows.shape[0], rows.shape[1], 128, float(scale)))
    f.write(rows.tobytes())

# the looked-up rows come in as `word_embeds`; the sequence length (positions) is read off attention_mask instead
rename = {gather.output[0]: "word_embeds", "input_ids": "attention_mask"}
g.node.remove(gather)
for n in g.node:
    n.input[:] = [rename.get(i, i) for i in n.input]
g.initializer.remove(init[TABLE])
g.input.remove(next(i for i in g.input if i.name == "input_ids"))
g.input.append(helper.make_tensor_value_info("word_embeds", onnx.TensorProto.FLOAT, ["batch", "seq", table.shape[1]]))
onnx.checker.check_model(m)
onnx.save(m, f"{out}/body.onnx")
print("table", rows.shape, "scale", float(scale))
