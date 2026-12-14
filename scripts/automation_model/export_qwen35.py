"""Convert dequantized MLX Qwen3.5 weights to WordTTS GGUF using llama.cpp b13005."""

import argparse
import json
import logging
import subprocess
import sys
from pathlib import Path
from tempfile import TemporaryDirectory


def export(fused, llama_cpp, quantize, output, contract, answer_head=None, quantization="Q8_0",
           diagnostic_f16=None):
    config = json.loads((fused / "config.json").read_bytes())
    if config.get("model_type") != "qwen3_5" or config.get("quantization"):
        raise ValueError("Expected dequantized Qwen3.5 MLX weights")
    if output.exists():
        raise FileExistsError(output)

    if diagnostic_f16 is not None:
        if diagnostic_f16 == output or diagnostic_f16.exists():
            raise FileExistsError(diagnostic_f16)
        if diagnostic_f16.parent != output.parent:
            raise ValueError("Keep the diagnostic file alongside the quantized output")

    sys.path[:0] = [str(llama_cpp / "gguf-py"), str(llama_cpp)]
    import gguf
    import numpy as np
    import torch
    from conversion.base import LazyTorchTensor
    from conversion.qwen import Qwen3_5TextModel
    from safetensors import safe_open

    answers = None
    if answer_head is not None:
        if not config.get("text_config", config).get("tie_word_embeddings"):
            raise ValueError("The trained answer head expects a tied Qwen3.5 source model")
        with safe_open(answer_head, framework="pt") as checkpoint:
            ids = checkpoint.get_tensor("ids").long()
            weights = checkpoint.get_tensor("weights").float()
        if (ids.ndim != 1 or len(ids) == 0 or len(ids.unique()) != len(ids)
                or weights.ndim != 2 or weights.shape[0] != len(ids)
                or not torch.isfinite(weights).all()):
            raise ValueError("Invalid answer head weights")
        answers = ids, weights

    offset_norms = (
        ".input_layernorm.weight", ".post_attention_layernorm.weight",
        "model.norm.weight", ".q_norm.weight", ".k_norm.weight",
    )
    # MLX has already added 1 to these RMSNorm weights and moved the convolution axis.
    norms = {}
    convolutions = []
    for shard in fused.glob("*.safetensors"):
        with safe_open(shard, framework="pt") as weights:
            for name in weights.keys():
                if name.endswith(offset_norms):
                    norms[name.removeprefix("language_model.")] = weights.get_tensor(name).float().numpy()
                if name.endswith(".conv1d.weight"):
                    convolutions.append(weights.get_slice(name).get_shape())
    if not norms or not convolutions or any(shape[-1] != 1 for shape in convolutions):
        raise ValueError("The tensors are not in the fused MLX Qwen3.5 layout")

    class MlxQwen35(Qwen3_5TextModel):
        model_arch = Qwen3_5TextModel.model_arch

        def modify_tensors(self, tensor, name, block):
            if answers is not None and name == "model.embed_tokens.weight":
                # Keep input embeddings intact and apply the trained residuals
                # only to the output rows used by the decision protocol.
                tokens, residuals = answers
                embedding = LazyTorchTensor.to_eager(tensor)
                if tokens.min() < 0 or tokens.max() >= embedding.shape[0] or residuals.shape[1] != embedding.shape[1]:
                    raise ValueError("Answer head dimensions do not match the base embeddings")
                head = embedding.clone()
                head[tokens] = (embedding[tokens].float() + residuals).to(embedding.dtype)
                yield "output.weight", head
            if name in norms:
                # The HF converter applies its usual +1. Do the inverse in F32
                # so the round trip preserves the fused scale exactly.
                tensor = tensor.to(torch.float32) - 1.0
                corrected.add(name)
            yield from super().modify_tensors(tensor, name, block)

    corrected = set()
    with TemporaryDirectory(prefix="wordtts-gguf-", dir=output.parent) as folder:
        f16 = Path(folder) / "model-f16.gguf"
        staged = Path(folder) / "model.gguf"
        converter = MlxQwen35(fused, gguf.LlamaFileType.MOSTLY_F16, f16)
        converter.write()
        if corrected != set(norms):
            raise ValueError(f"Converted only {len(corrected)} of {len(norms)} RMSNorm tensors")
        subprocess.run([
            str(quantize), "--override-kv", f"wordtts.decision_contract=str:{contract}",
            str(f16), str(staged), quantization,
        ], check=True)
        expected = {converter.map_tensor_name(name): scale for name, scale in norms.items()}
        reader = gguf.GGUFReader(staged)
        if answers is not None and not any(tensor.name == "output.weight" for tensor in reader.tensors):
            raise ValueError("GGUF is missing the trained output head")
        for tensor in reader.tensors:
            if tensor.name in expected and not np.array_equal(tensor.data, expected.pop(tensor.name)):
                raise ValueError(f"GGUF RMSNorm scale differs from the fused weights: {tensor.name}")
        if expected:
            raise ValueError(f"GGUF is missing RMSNorm tensors: {', '.join(expected)}")
        del reader
        if diagnostic_f16 is not None:
            # Intermediate file has no decision metadata. Only for offline comparisons.
            diagnostic_f16.hardlink_to(f16)
        output.hardlink_to(staged)
    print(f"Exported {output} with {len(corrected)} RMSNorm scales preserved.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("fused", type=Path)
    parser.add_argument("llama_cpp", type=Path)
    parser.add_argument("quantize", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--contract", required=True)
    parser.add_argument("--answer-head", type=Path, help="Trained residuals for the candidate answer tokens")
    parser.add_argument("--quantization", choices=("Q8_0", "Q4_K_M"), default="Q8_0")
    parser.add_argument("--diagnostic-f16", type=Path,
                        help="Retain intermediate F16 GGUF for offline replay only")
    args = parser.parse_args()
    logging.basicConfig(level=logging.INFO)
    try:
        export(args.fused.resolve(), args.llama_cpp.resolve(), args.quantize.resolve(),
               args.output.resolve(), args.contract, args.answer_head, args.quantization,
               args.diagnostic_f16.resolve() if args.diagnostic_f16 else None)
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        parser.exit(1, f"{error}\n")
