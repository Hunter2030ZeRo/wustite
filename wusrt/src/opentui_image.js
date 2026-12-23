// OpenTUI 0.9.17, Linux x86-64, context ABI 2.
import { dlopen } from "wusrt:ffi";
const native = dlopen(nativePath, {
  ot_context_abi_version: { returns: "u32" },
  ot_context_create: { args: ["buffer", "buffer"], returns: "i32" },
  ot_context_destroy: { args: ["ptr"], returns: "i32" },
  ot_image_decode: { args: ["ptr", "buffer", "u64", "buffer"], returns: "i32" },
  ot_image_destroy: { args: ["ptr", "buffer"], returns: "i32" },
  ot_image_get_info: { args: ["ptr", "buffer", "buffer"], returns: "i32" },
  ot_image_copy_pixels: { args: ["ptr", "buffer", "buffer", "u64", "u32", "u32"], returns: "i32" },
});
const api = native.symbols;
if (api.ot_context_abi_version() !== 2) {
  native.close();
  throw Error("OpenTUI context ABI 2 required");
}
function checked(operation, ...args) {
  const status = api[operation](...args);
  if (status !== 0) throw Error(operation + " failed (" + status + ")");
}
decodeImage = (bytes) => {
  if (!(bytes instanceof Uint8Array) || !bytes.byteLength)
    throw TypeError("expected encoded image bytes");
  // struct_size, ABI version, flags, object capacity, render cells, reserved.
  const options = new Uint32Array([32, 2, 0, 1, 1, 0, 0, 0]);
  const context = new BigUint64Array(1);
  const handle = new BigUint64Array(2);
  const info = new Uint32Array(8);
  checked("ot_context_create", options, context);
  const ptr = context[0];
  try {
    checked("ot_image_decode", ptr, bytes, bytes.byteLength, handle);
    try {
      checked("ot_image_get_info", ptr, handle, info);
      const [width, height] = info;
      if (!width || !height || width * height > 16777216)
        throw RangeError("invalid artwork dimensions");
      const data = new Uint8Array(width * height * 4);
      checked("ot_image_copy_pixels", ptr, handle, data, data.length, width * 4, 0);
      return NativeImage.fromRgba(data, width, height);
    } finally {
      checked("ot_image_destroy", ptr, handle);
    }
  } finally {
    checked("ot_context_destroy", ptr);
  }
};
