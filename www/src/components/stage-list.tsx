"use client";

import { motion, useReducedMotion } from "motion/react";

/**
 * The stepped terminal's stage rail, as buttons: each stage is clickable, and
 * the label and owner are separate text nodes so copied text reads correctly.
 */

type StageStatus = "pending" | "active" | "done";

/** Each stage's status, and the sentence the live region announces. */
function stageRows(stages: Stage[], current: number) {
  const complete = current >= stages.length;
  const status = (i: number): StageStatus =>
    i < current ? "done" : i === current && !complete ? "active" : "pending";
  const rows = stages.map((stage, i) => ({ ...stage, status: status(i) }));
  const active = rows.find((row) => row.status === "active");
  const sentence = complete
    ? `All ${stages.length} steps complete`
    : active
      ? `${active.label}, step ${current + 1} of ${stages.length}`
      : "";
  return { rows, complete, sentence };
}

export type Stage = {
  id: string;
  label: string;
  /** Who owns this stage. Shown once it is done — see the width note below. */
  meta?: string;
};

export function StageList({
  stages,
  current,
  label,
  onSelect,
}: {
  stages: Stage[];
  current: number;
  /** Names the rail for a screen reader. */
  label: string;
  /** Called with the stage index to move to. */
  onSelect: (index: number) => void;
}) {
  const { rows, complete, sentence } = stageRows(stages, current);
  const reduced = useReducedMotion() === true;

  return (
    <div className="w-full">
      <ol aria-label={label} className="space-y-0.5">
        {rows.map((row, i) => {
          const tone =
            row.status === "done"
              ? "text-muted-foreground"
              : row.status === "active"
                ? "font-medium text-foreground"
                : "text-muted-foreground";

          return (
            <li key={row.id}>
              <button
                type="button"
                aria-current={row.status === "active" ? "step" : undefined}
                onClick={() => onSelect(i)}
                className="hover:bg-muted focus-visible:outline-primary flex h-7 w-full items-center gap-2.5 rounded-md px-1 text-left transition-colors focus-visible:outline-2 focus-visible:outline-offset-1"
              >
                <span className="relative grid size-4 shrink-0 place-items-center">
                  {row.status === "done" ? (
                    <span className="grid size-4 place-items-center rounded-md bg-[color-mix(in_oklab,var(--color-emerald-600)_16%,transparent)] text-emerald-600">
                      <svg
                        viewBox="0 0 256 256"
                        width="11"
                        height="11"
                        fill="none"
                        aria-hidden
                      >
                        <polyline
                          points="216 72 104 184 48 128"
                          stroke="currentColor"
                          strokeWidth="26"
                          strokeLinecap="round"
                          strokeLinejoin="round"
                        />
                      </svg>
                    </span>
                  ) : row.status === "active" ? (
                    <motion.svg
                      viewBox="0 0 16 16"
                      className="text-muted-foreground size-3"
                      aria-hidden
                      animate={reduced ? { rotate: 0 } : { rotate: 360 }}
                      transition={
                        reduced
                          ? { duration: 0 }
                          : { duration: 0.8, ease: "linear", repeat: Infinity }
                      }
                    >
                      <circle
                        cx="8"
                        cy="8"
                        r="6"
                        fill="none"
                        stroke="currentColor"
                        strokeOpacity="0.25"
                        strokeWidth="2"
                      />
                      <path
                        d="M8 2 a6 6 0 0 1 6 6"
                        fill="none"
                        stroke="currentColor"
                        strokeWidth="2"
                        strokeLinecap="round"
                      />
                    </motion.svg>
                  ) : (
                    <span className="bg-input size-[5px] rounded-sm" />
                  )}
                </span>

                {row.status === "active" && !reduced ? (
                  <motion.span
                    className="min-w-0 flex-1 truncate bg-[linear-gradient(90deg,var(--muted-foreground)_38%,var(--foreground)_50%,var(--muted-foreground)_62%)] [background-size:220%_100%] bg-clip-text text-[12.5px] font-medium text-transparent"
                    animate={{ backgroundPosition: ["120% 0", "-120% 0"] }}
                    transition={{
                      duration: 1.6,
                      ease: "linear",
                      repeat: Infinity,
                    }}
                  >
                    {row.label}
                  </motion.span>
                ) : (
                  <span
                    className={`min-w-0 flex-1 truncate text-[12.5px] transition-colors duration-200 ${tone}`}
                  >
                    {row.label}
                  </span>
                )}

                {row.meta ? (
                  <span
                    aria-hidden={row.status !== "done"}
                    className={`shrink-0 transition-opacity duration-200 ${
                      row.status === "done" ? "opacity-100" : "opacity-0"
                    }`}
                  >
                    <span className="sr-only">, </span>
                    <span className="text-muted-foreground font-mono text-xs tabular-nums">
                      {row.meta}
                    </span>
                  </span>
                ) : null}
              </button>
            </li>
          );
        })}
      </ol>

      <span role="status" className="sr-only">
        {complete ? "All stages complete" : sentence}
      </span>
    </div>
  );
}
