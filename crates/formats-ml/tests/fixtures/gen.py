# Regenerates the formats-ml fixtures. Every output is ours (generated here from constants).
# Run: uv run --python 3.12 --with numpy --with torch --with onnx --with safetensors --with gguf python gen.py
# The malicious-looking pickles are only ever *written* (pickle.dumps never calls the reduced callable)
# and are only ever scanned by the Rust tests, never loaded.
import os, pickle, collections
import numpy as np

here = os.path.dirname(os.path.abspath(__file__))
p = lambda n: os.path.join(here, n)

# --- numpy
a = np.arange(6, dtype=np.float32).reshape(2, 3)
np.save(p("arr.npy"), a)
np.save(p("fortran.npy"), np.asfortranarray(np.arange(12, dtype=">i2").reshape(3, 4)))
np.save(p("obj.npy"), np.array([{"a": 1}, "x", None], dtype=object), allow_pickle=True)
np.savez_compressed(p("arrs.npz"), weights=a, bias=np.array([1, 2, 3], dtype=np.int64))

# --- plain pickles
with open(p("data_p4.pkl"), "wb") as f:
    pickle.dump({"name": "demo", "values": [1, 2.5, None, True], "tags": {"a", "b"},
                 "od": collections.OrderedDict(x=1)}, f, protocol=4)
with open(p("data_p0.pkl"), "wb") as f:
    pickle.dump({"name": "demo", "values": [1, 2.5, None]}, f, protocol=0)
with open(p("numpy_p2.pkl"), "wb") as f:
    pickle.dump(a, f, protocol=2)

class Evil:
    def __reduce__(self):
        return (os.system, ("echo pwned",))
with open(p("evil_p4.pkl"), "wb") as f:
    f.write(pickle.dumps(Evil(), protocol=4))
# protocol 0 GLOBAL + REDUCE, hand-assembled
with open(p("evil_p0.pkl"), "wb") as f:
    f.write(b"cos\nsystem\n(S'echo pwned'\ntR.")

# --- safetensors
from safetensors.numpy import save_file
save_file({"embed.weight": np.ones((4, 3), dtype=np.float16), "head.bias": np.zeros((3,), dtype=np.float32)},
          p("tiny.safetensors"), metadata={"format": "pt", "note": "fixture"})

# --- torch
import torch
torch.manual_seed(0)
m = torch.nn.Sequential(torch.nn.Linear(3, 4), torch.nn.ReLU(), torch.nn.Linear(4, 2))
m[2].weight.data = m[2].weight.data.half()
torch.save(m.state_dict(), p("model.pt"))
torch.save({"epoch": 3, "model": m.state_dict()}, p("legacy.pth"), _use_new_zipfile_serialization=False)

# --- onnx
import onnx
from onnx import helper, TensorProto, numpy_helper
W = numpy_helper.from_array(np.ones((3, 4), dtype=np.float32), "W")
B = numpy_helper.from_array(np.zeros((4,), dtype=np.float32), "B")
nodes = [helper.make_node("MatMul", ["x", "W"], ["h"], name="mm"),
         helper.make_node("Add", ["h", "B"], ["h2"], name="add"),
         helper.make_node("Relu", ["h2"], ["y"], name="relu")]
g = helper.make_graph(nodes, "tiny", [helper.make_tensor_value_info("x", TensorProto.FLOAT, ["batch", 3])],
                      [helper.make_tensor_value_info("y", TensorProto.FLOAT, ["batch", 4])], [W, B])
model = helper.make_model(g, producer_name="theuth-fixture", opset_imports=[helper.make_opsetid("", 17)])
model.metadata_props.append(onnx.StringStringEntryProto(key="author", value="theuth"))
onnx.checker.check_model(model)
onnx.save(model, p("tiny.onnx"))

# --- gguf
import gguf
w = gguf.GGUFWriter(p("tiny.gguf"), "llama")
w.add_context_length(128)
w.add_block_count(1)
w.add_name("tiny-fixture")
w.add_tokenizer_model("llama")
w.add_token_list(["<s>", "</s>", "hi"])
w.add_chat_template("{{ messages }}")
w.add_tensor("token_embd.weight", np.ones((3, 32), dtype=np.float32))
w.add_tensor("output_norm.weight", np.ones((32,), dtype=np.float16))
q = gguf.quants.quantize(np.ones((2, 32), dtype=np.float32), gguf.GGMLQuantizationType.Q8_0)
w.add_tensor("blk.0.attn_q.weight", q, raw_shape=q.shape, raw_dtype=gguf.GGMLQuantizationType.Q8_0)
w.write_header_to_file(); w.write_kv_data_to_file(); w.write_tensors_to_file(); w.close()
print("ok")
