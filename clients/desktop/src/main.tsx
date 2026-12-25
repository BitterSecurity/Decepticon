import React from "react";
import { createRoot } from "react-dom/client";
import { App } from "./app";
import "./glass/glass.css";
import "./glass-navigation.css";
import "./style.css";

createRoot(document.getElementById("root")!).render(<React.StrictMode><App /></React.StrictMode>);
