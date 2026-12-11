// @ts-check
import js from "@eslint/js";
import tseslint from "typescript-eslint";

/** Ways to turn a string into markup. Untrusted text (issue bodies, inputs, results) must stay text (design decision 13). */
const markupSinks = ["innerHTML", "outerHTML", "insertAdjacentHTML", "srcdoc"].map((property) => ({
  property,
  message: "Set untrusted text with textContent or the h() helper, never as markup (design decision 13).",
}));

export default tseslint.config(
  { ignores: ["dist/", "node_modules/", "test-results/", "playwright-report/"] },
  js.configs.recommended,
  ...tseslint.configs.strictTypeChecked,
  {
    languageOptions: {
      parserOptions: {
        projectService: true,
        tsconfigRootDir: import.meta.dirname,
      },
    },
    rules: {
      "@typescript-eslint/restrict-template-expressions": ["error", { allowNumber: true }],
      "no-restricted-syntax": [
        "error",
        ...markupSinks.map(({ property, message }) => ({
          selector: `MemberExpression[property.name='${property}']`,
          message,
        })),
        { selector: "CallExpression[callee.property.name='write'][callee.object.name='document']", message: "No document.write." },
      ],
      "no-eval": "error",
      "no-implied-eval": "error",
      "no-new-func": "error",
    },
  },
  {
    files: ["eslint.config.js"],
    ...tseslint.configs.disableTypeChecked,
  },
);
