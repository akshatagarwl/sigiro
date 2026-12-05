import { useLocalStorage } from "@/hooks/use-local-storage";
import { CONTROLS_KEY } from "@/lib/constants/local-storage";
import { createContext, useContext } from "react";

interface ControlsContextType {
  open: boolean;
  setOpen: React.Dispatch<React.SetStateAction<boolean>>;
}

export const ControlsContext = createContext<ControlsContextType | null>(null);

export function ControlsProvider({
  children,
  defaultOpen = true,
  storageKey = CONTROLS_KEY,
}: {
  children: React.ReactNode;
  defaultOpen?: boolean;
  storageKey?: string;
}) {
  const [open, setOpen] = useLocalStorage(storageKey, defaultOpen);

  return (
    <ControlsContext.Provider value={{ open, setOpen }}>
      <div
        
        
        className="group/controls min-h-0 flex-1"
        data-expanded={open}
      >
        {children}
      </div>
    </ControlsContext.Provider>
  );
}

export function useControls() {
  const context = useContext(ControlsContext);

  if (!context) {
    throw new Error("useControls must be used within a ControlsProvider");
  }

  return context as ControlsContextType;
}
