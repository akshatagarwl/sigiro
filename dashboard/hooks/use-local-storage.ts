"use client";

import { useCallback, useEffect, useRef, useState } from "react";

function getItemFromLocalStorage<T>(key: string, fallback: T): T {
  if (typeof window === "undefined") return fallback;
  try {
    const item = window.localStorage.getItem(key);
    return item ? JSON.parse(item) : fallback;
  } catch {
    return fallback;
  }
}

export function useLocalStorage<T>(
  key: string,
  initialValue: T,
): [T, React.Dispatch<React.SetStateAction<T>>] {
  
  
  
  
  const [storedValue, setStoredValue] = useState<T>(initialValue);
  const initialValueRef = useRef(initialValue);
  
  
  
  
  
  const dirtyKeyRef = useRef<string | null>(null);
  const isMountRunRef = useRef(true);

  
  
  
  useEffect(() => {
    initialValueRef.current = initialValue;
  });

  useEffect(() => {
    const isMountRun = isMountRunRef.current;
    isMountRunRef.current = false;
    
    if (isMountRun && dirtyKeyRef.current === key) return;
    dirtyKeyRef.current = null;
    setStoredValue(getItemFromLocalStorage(key, initialValueRef.current));
  }, [key]);

  const setValue: React.Dispatch<React.SetStateAction<T>> = useCallback(
    (value) => {
      dirtyKeyRef.current = key;
      setStoredValue((prev) => {
        const newValue = value instanceof Function ? value(prev) : value;
        
        queueMicrotask(() => {
          try {
            window.localStorage.setItem(key, JSON.stringify(newValue));
          } catch {
            
          }
        });
        return newValue;
      });
    },
    [key],
  );

  return [storedValue, setValue];
}
