import { test } from "node:test";
import assert from "node:assert/strict";
import { goalIdOf, goalInQuery, goalUrl } from "./goalToken.ts";
import { linkTargetOf } from "./markdown.ts";

test("NIT-812: a goal:<n> token names that goal, whatever its case, and nothing else does", () => {
  assert.equal(goalIdOf("goal:27"), 27);
  assert.equal(goalIdOf("GOAL:27"), 27, "the hash upper-cases what follows @");
  for (const token of ["ask:27", "NIT-27", "goal:", "goal:x", null]) assert.equal(goalIdOf(token), null, String(token));
});

test("NIT-812: the link copied from a goal opens that goal, and the hash keeps it", () => {
  assert.equal(goalIdOf(linkTargetOf(goalUrl(27))), 27);
  assert.equal(goalInQuery("goal=27"), 27);
  assert.equal(goalInQuery("goal=x"), null);
  assert.equal(goalInQuery(""), null);
});
