local pebrel = require 'pebrel'
local config = pebrel.config_builder()

-- Configuración de PoxiTerminal en Lua. Tras editarla, ejecuta `poxiterminal config check` para
-- comprobar la sintaxis y los campos.
-- Los nombres de los campos y sus valores son identificadores fijos en inglés; los comentarios
-- explican qué se puede cambiar sin riesgo.

-- Líneas del historial que se conservan. Cuantas más, más memoria.
config.scrolling = {
    history = 10000,
}

-- Ejemplo de fuente. Quita el `--` del principio de cada línea de abajo para activarlo.
-- config.font = {
--     normal = { family = 'Maple Mono Normal NF CN', style = 'Regular' },
--     size = 13.0,
--     builtin_box_drawing = true,
-- }

-- Ejemplo de ventana. opacity va de 0.0 a 1.0.
-- config.window = {
--     opacity = 0.96,
--     decorations = 'Full',
--     dynamic_title = true,
--     padding = { x = 8, y = 8 },
-- }

-- Ejemplo de cursor.
-- config.cursor = {
--     style = { shape = 'Beam', blinking = 'On' },
--     unfocused_hollow = true,
-- }

-- El color de texto, el de fondo y la paleta ANSI se pueden cambiar por separado.
-- config.colors = {
--     primary = { foreground = '#d8dee9', background = '#16181d' },
-- }

-- El shell por defecto puede ser un programa o un programa con argumentos.
-- config.terminal = {
--     shell = { program = 'pwsh.exe', args = { '-NoLogo' } },
-- }

-- Ejemplo para Linux: elegir el shell según el sistema y compartir este archivo con Windows.
-- if pebrel.platform.os == 'linux' then
--     config.terminal = { shell = '/bin/bash' }
-- end

-- Variables de entorno que se añaden a cada terminal nueva.
-- config.env = {
--     EDITOR = 'nvim',
-- }

-- Perfiles de acceso rápido. Una lista vacía debe ser pebrel.array(), no una tabla vacía {}.
-- config.profiles = pebrel.array {
--     { name = 'SSH de producción', command = 'ssh', args = { 'usuario@servidor' } },
--     { name = 'Proyecto', command = 'pwsh.exe', args = { '-NoLogo' }, cwd = 'D:/src/proyecto' },
-- }

-- Una configuración grande se puede repartir en módulos vecinos; por ejemplo, theme.lua puede
-- devolver una tabla de colores:
-- local theme = require 'theme'
-- config.colors = theme
-- Los archivos Lua que cargues con require también se vigilan para recargarse en vivo.

-- Los campos desconocidos dan error por defecto. Desactivarlo ayuda a migrar, pero no lo dejes así:
-- config:set_strict_mode(false)

return config
