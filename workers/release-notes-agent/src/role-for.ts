// The role a worker process performs, from its configuration: Claude's
// models, or the fakes when MAGENT_FAKE_MODELS=1 (T2.2).

import { ClaudeClassifier } from "./classifier.js";
import { ClaudeDrafter } from "./claude-drafter.js";
import type { Config } from "./config.js";
import { FAKE_VERSION, FakeClassifier, FakeDrafter, FakeSummariser, FakeTranslator } from "./fakes.js";
import {
  classifierRole,
  drafterRole,
  plannerRole,
  planRole,
  type Role,
  summariserRole,
  translatorRole,
} from "./roles.js";
import { ClaudeSummariser } from "./summariser.js";
import { ClaudeTranslator } from "./translator.js";

export function roleFor(config: Config): Role {
  if (config.fakeModels) {
    switch (config.role) {
      case "planner":
        // The planner is code, but its results are marked too, so a fake
        // run's metrics stay apart from a real one's on every rung.
        return plannerRole(config.repo, undefined, FAKE_VERSION);
      case "drafter":
        return drafterRole(new FakeDrafter());
      case "summariser":
        return summariserRole(new FakeSummariser());
      case "translator":
        return translatorRole(new FakeTranslator());
      case "classifier":
        return classifierRole(new FakeClassifier(), config.threshold);
      case "plan":
        return planRole(FAKE_VERSION);
    }
  }
  const model = config.model === undefined ? {} : { model: config.model };
  switch (config.role) {
    case "planner":
      return plannerRole(config.repo);
    case "drafter":
      return drafterRole(new ClaudeDrafter({ repo: config.repo, ...model }));
    case "summariser":
      return summariserRole(new ClaudeSummariser({ repo: config.repo, ...model }));
    case "translator":
      return translatorRole(new ClaudeTranslator(model));
    case "classifier":
      return classifierRole(new ClaudeClassifier(model), config.threshold);
    case "plan":
      return planRole();
  }
}
