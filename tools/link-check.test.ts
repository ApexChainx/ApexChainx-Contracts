import assert from "node:assert/strict";
import { mkdtempSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";

import { checkLinksInFile, extractLocalLinks } from "./link-check.ts";

test("extractLocalLinks ignores external and anchor links", () => {
  const markdown = "See [Code of Conduct](CODE_OF_CONDUCT.md), [docs](./docs/PROJECT_CONTEXT.md), [section](#section), and [external](https://example.com).";
  assert.deepEqual(extractLocalLinks(markdown), ["CODE_OF_CONDUCT.md", "./docs/PROJECT_CONTEXT.md"]);
});

test("checkLinksInFile reports missing targets", () => {
  const tempDir = mkdtempSync(path.join(os.tmpdir(), "link-check-"));
  const filePath = path.join(tempDir, "CONTRIBUTING.md");
  writeFileSync(filePath, "See [ok](./ok.txt) and [missing](./missing.txt).\n");
  writeFileSync(path.join(tempDir, "ok.txt"), "ok\n");

  try {
    const result = checkLinksInFile(filePath);
    assert.equal(result.missing.length, 1);
    assert.equal(result.missing[0]?.target, "./missing.txt");
  } finally {
    rmSync(tempDir, { recursive: true, force: true });
  }
});

test("checkLinksInFile reports missing targets with stable ordering", () => {
  const tempDir = mkdtempSync(path.join(os.tmpdir(), "link-check-order-"));
  const filePath = path.join(tempDir, "README.md");
  writeFileSync(
    filePath,
    "See [z](./z-missing.txt), [a](./a-missing.txt), [m](./m-missing.txt), and [ok](./ok.txt).\n",
  );
  writeFileSync(path.join(tempDir, "ok.txt"), "ok\n");

  try {
    const first = checkLinksInFile(filePath);
    const second = checkLinksInFile(filePath);
    assert.deepEqual(
      first.missing.map((entry) => entry.target),
      ["./z-missing.txt", "./a-missing.txt", "./m-missing.txt"],
    );
    assert.deepEqual(first.missing, second.missing);
  } finally {
    rmSync(tempDir, { recursive: true, force: true });
  }
});

test("checkLinksInFile resolves the repository contributing guide", () => {
  const result = checkLinksInFile(path.resolve("CONTRIBUTING.md"));
  assert.equal(result.missing.length, 0);
});

test("checkLinksInFile resolves the repository docs set", () => {
  const docsDir = path.resolve("docs");
  const markdownFiles = readdirSync(docsDir)
    .filter((entry) => entry.endsWith(".md"))
    .sort();

  assert.ok(markdownFiles.length > 0, "expected at least one markdown file in docs/");

  for (const file of markdownFiles) {
    const result = checkLinksInFile(path.join(docsDir, file));
    assert.deepEqual(
      result.missing,
      [],
      `expected no missing links in docs/${file}`,
    );
  }
});