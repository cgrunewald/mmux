// Browser stand-ins for the node: modules lib.mjs and the SDK import (the preview never touches files).
const no = () => { throw new Error("not in the preview"); };
export const mkdir = no, readdir = no, readFile = no, rename = no, stat = no, writeFile = no;
export const homedir = () => "/home/you";
export const join = (...p) => p.join("/");
export const randomBytes = (n) => crypto.getRandomValues(new Uint8Array(n));
export const createConnection = no, createInterface = no, existsSync = () => false;
export default {};
