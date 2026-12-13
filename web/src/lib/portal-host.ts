/*
 * Where a dialog that renders into a portal goes: the body, unless a page
 * frames the app in a box of its own. The standalone preview does so for its
 * 1440 and 390 viewports, and points this at the frame, so that a sheet along
 * the bottom of a phone stays along the bottom of the framed phone rather
 * than of the browser window.
 */
import { createContext, type RefObject } from "react";

export const PortalHost = createContext<RefObject<HTMLElement | null> | null>(null);
