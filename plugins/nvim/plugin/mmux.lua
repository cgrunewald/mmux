-- Auto-setup with defaults; set vim.g.mmux_no_auto_setup = 1 to call require('mmux').setup{} yourself.
if vim.g.loaded_mmux or vim.g.mmux_no_auto_setup then
  return
end
vim.g.loaded_mmux = 1
require("mmux").setup()
