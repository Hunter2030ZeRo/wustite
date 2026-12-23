setTimeout(() => {
  throw new Error("unexpected timer after failure");
}, 150);
await Promise.reject(new Error("entry failed"));
