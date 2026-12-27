import React from "react";
import { createRoot } from "react-dom/client";
import { App } from "./app";
import "./geist-font.css";
import "./design-system.css";
import "./flat-theme.css";
import "./glass/glass.css";
import "./atmosphere.css";
import "./desktop.css";
import "./conversation-surface.css";
import "./glass-navigation.css";
import "./decepticon-exceptions.css";

createRoot(document.getElementById("root")!).render(<React.StrictMode><App /></React.StrictMode>);