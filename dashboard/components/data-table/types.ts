import type { SerializableDisplayConfig } from "@/lib/table-schema/types";
import type { JSX } from "react";

export type SearchParams = {
  [key: string]: string | string[] | undefined;
};

export type DatePreset = {
  label: string;
  from: Date;
  to: Date;
  shortcut: string;
};


export type Option = {
  label: string;
  value: string | boolean | number | undefined;
};

export type Input = {
  type: "input";
  options?: Option[];
};

/**
 * What a checkbox filter hands its option component: the option, plus the
 * field's `options` as they are at render time — a field filled from facets
 * only has them then — for anything that depends on the siblings, like
 * alignment. It is the whole list, not the rows the search box leaves
 * visible, so what depends on it holds still while the user types.
 */
export type CheckboxOptionProps = Option & { options?: Option[] };

export type Checkbox = {
  type: "checkbox";
  component?: (props: CheckboxOptionProps) => JSX.Element | null;
  options?: Option[];
};

export type Slider = {
  type: "slider";
  min: number;
  max: number;
  
  options?: Option[];
  unit?: string;
};

export type Timerange = {
  type: "timerange";
  options?: Option[]; 
  presets?: DatePreset[];
};

export type Base<TData> = {
  label: string;
  value: keyof TData;
  /**
   * Defines if the accordion in the filter bar is open by default
   */
  defaultOpen?: boolean;
  /**
   * Defines if the command input is disabled for this field
   */
  commandDisabled?: boolean;
};

export type DataTableCheckboxFilterField<TData> = Base<TData> & Checkbox;
export type DataTableSliderFilterField<TData> = Base<TData> & Slider;
export type DataTableInputFilterField<TData> = Base<TData> & Input;
export type DataTableTimerangeFilterField<TData> = Base<TData> & Timerange;

export type DataTableFilterField<TData> =
  | DataTableCheckboxFilterField<TData>
  | DataTableSliderFilterField<TData>
  | DataTableInputFilterField<TData>
  | DataTableTimerangeFilterField<TData>;

/** ----------------------------------------- */

export type SheetField<TData, TMeta = Record<string, unknown>> = {
  id: keyof TData;
  label: string;
  
  
  
  type: "readonly" | "input" | "checkbox" | "slider" | "timerange";
  display?: SerializableDisplayConfig;
  component?: (
    
    props: TData & {
      metadata?: {
        totalRows: number;
        filterRows: number;
        totalRowsFetched: number;
      } & TMeta;
    },
  ) => JSX.Element | null | string;
  condition?: (props: TData) => boolean;
  className?: string;
  skeletonClassName?: string;
};
