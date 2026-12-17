import { createHash } from "node:crypto";

export function stabilitySha(tree) {
  const normalizedIds = tree
    .replace(/\[(\d+)\]/g, "[#]")
    .replace(/^(\s*[a-z]{1,5} )#\d+(?=\s)/gm, "$1##");
  return createHash("sha256").update(normalizedIds).digest("hex");
}
