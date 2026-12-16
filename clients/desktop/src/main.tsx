import React from "react";
import { createRoot } from "react-dom/client";
import { App } from "./work-screen";
import "./style.css";
import "./work-screen.css";
import "./work-workspace.css";

createRoot(document.getElementById("root")!).render(<React.StrictMode><App /></React.StrictMode>);
