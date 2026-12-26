// Records zod's error messages for the schemas the client validates with.
import { z } from "zod";

const schemas = {
  count: z.number().int().nonnegative(), object: z.object({}), string: z.string(), boolean: z.boolean(),
  record: z.record(z.string(), z.number()), array: z.array(z.string()).max(2), enum: z.enum(["a", "b"]),
  union: z.union([z.string(), z.number()]),
};
const cases = {
  count: [undefined, null, "x", 1.5, -1, -1.5, 1e300, -1e300], object: [undefined, null, [], 1],
  string: [undefined, 4, {}], boolean: [undefined, "x"], record: [[], { a: "x", b: null }],
  array: [{}, ["a", "b", 3]], enum: ["c", 4, undefined], union: [true, undefined],
};
const out = Object.entries(cases).flatMap(([schema, values]) => values.map((value) => ({
  schema, value, message: z.object({ field: schemas[schema] }).safeParse({ field: value }).error.message,
})));
console.log(JSON.stringify(out, null, 1));
