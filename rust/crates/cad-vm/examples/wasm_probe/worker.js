import init, { check_runtime, draw_plan, read_fixture } from "./wasm_probe.js";

// Fetch only local, fixed inputs. Once ready, even the first drawing can run offline.
async function prepare() {
  const [, response] = await Promise.all([init(), fetch("./lineweights.dwg")]);
  if (!response.ok) throw new Error("Missing public lineweights.dwg fixture");
  // Check both the declared and decoded sizes before copying to Wasm memory.
  const maxBytes = 1024 * 1024;
  if (Number(response.headers.get("content-length")) > maxBytes) throw new Error("Fixture too large");
  const fixture = new Uint8Array(await response.arrayBuffer());
  if (fixture.byteLength > maxBytes) throw new Error("Fixture too large");
  self.onmessage = () => {
    try {
      check_runtime();
      const start = performance.now();
      const plan = draw_plan();
      try {
        const drawMs = performance.now() - start;
        const bytes = plan.bytes;
        const preview = JSON.parse(plan.preview);
        const readStart = performance.now();
        const count = read_fixture(fixture);
        const readMs = performance.now() - readStart;
        if (count !== 95) throw new Error("Expected 95 model-space entities in lineweights.dwg");
        self.postMessage({ bytes, preview, count, drawMs, readMs }, [bytes.buffer]);
      } finally {
        plan.free();
      }
    } catch (error) {
      self.postMessage({ error: String(error) });
    }
  };
  self.postMessage({ ready: true });
}

prepare().catch(error => self.postMessage({ error: String(error) }));
