# Measurement scenes for the larp fork (Porto tasks M9 and M26, ADR 0040; adapted from
# moesuito-dev/victory-native tools/measure/scenes.ps1 at commit
# de82dc152f928e74360a0283e1c709933b9efcba, GPL-3.0-or-later, Porto and victory-native
# contributors).
#
# Read by auto-run.ps1 -Scene <name> through SceneSteps.ps1 as pure constant data.
# No machine paths and nothing from the game: Save is the folder name under ScenesDir (harness.psd1),
# or 'street' for RestoreSave. Save folders stay outside every repository (Porto ADR 0022).
#
# All scenes default to Console = 'series-x' (frame generation off; ADR 0004).
# Screen-check thresholds below come from victory-native and should be visually verified on
# machine A during the initial larp calibration runs.
@{
    # Reference scene: walking sideways in circles on the street by the marina.
    street   = @{
        Save = 'street'; SaveDigest = '342FBC7F1CE0A83B'; Console = 'series-x'; HoldKey = 'A'; SettleSec = 20; MeasureSec = 300; ShotEverySec = 15
        Steps = 'expect world 30; measure'
        Valid = 'character on the street by the marina, daylight, the world drawn (no black or frozen image)'
        Protocol = 'PROTOCOLO-BASELINE-RUA.md'
        InScene = 'world'
        Checks = @{ world = @{ Regions = @(@{ X = 0.05; Y = 0.45; W = 0.40; H = 0.40; StdMin = 12 }, @{ X = 0.60; Y = 0.76; W = 0.25; H = 0.06; StdMin = 3 }); DrawsMin = 1000 } }
    }
    # Pause menu -> Map held open for the window.
    menus    = @{
        Save = 'street'; SaveDigest = '342FBC7F1CE0A83B'; Console = 'series-x'; SettleSec = 20; MeasureSec = 300; ShotEverySec = 15
        Steps = 'expect world 30; Esc; expect pause 10; Enter; expect map 15; shot; measure'
        Valid = 'the map open over the whole screen (island, sea, and top tabs), not the street or pause list'
        Protocol = 'PROTOCOLO-CENA-MENUS.md'
        InScene = 'world'
        Checks = @{
            world = @{ Regions = @(@{ X = 0.05; Y = 0.45; W = 0.40; H = 0.40; StdMin = 12 }, @{ X = 0.60; Y = 0.76; W = 0.25; H = 0.06; StdMin = 3 }); DrawsMin = 1000 }
            pause = @{ Regions = @(@{ X = 0.02; Y = 0.62; W = 0.24; H = 0.30; LumaMin = 20; LumaMax = 50; StdMax = 8 }, @{ X = 0.02; Y = 0.42; W = 0.24; H = 0.45; StdMin = 12 }); DrawsMax = 200 }
            map   = @{ Regions = @(@{ X = 0.02; Y = 0.62; W = 0.24; H = 0.30; LumaMin = 110 }, @{ X = 0.55; Y = 0.15; W = 0.35; H = 0.15; LumaMin = 140 }); DrawsMin = 200; DrawsMax = 1000 }
        }
    }
    # Opening cutscene of a new game. Uses Shift as larp's start-screen load key (porto#604 item 3).
    cutscene = @{
        Save = 'cutscene'; SaveDigest = '46E43FD7F1952FB3'; Console = 'series-x'; SettleSec = 0; MeasureSec = 300; ShotEverySec = 15
        BootSteps = 'expect title 240; Shift; expect cinema 120'
        Steps = 'shot; measure'
        Valid = 'the opening sequence, letterboxed (black bands top and bottom), not a menu, logo, or black screen'
        Protocol = 'PROTOCOLO-CENA-CUTSCENE.md'
        Checks = @{
            title  = @{ Regions = @(@{ X = 0.05; Y = 0.45; W = 0.40; H = 0.40; LumaMin = 25; LumaMax = 40; StdMax = 3 }, @{ X = 0.73; Y = 0.93; W = 0.25; H = 0.05; StdMin = 30 }); DrawsMax = 50 }
            cinema = @{ Regions = @(@{ X = 0.45; Y = 0.005; W = 0.50; H = 0.04; LumaMax = 4; StdMax = 3 }, @{ X = 0.05; Y = 0.955; W = 0.90; H = 0.04; LumaMax = 4; StdMax = 3 }, @{ X = 0.05; Y = 0.45; W = 0.40; H = 0.40; StdMin = 3 }); DrawsMin = 500 }
        }
    }
    # Interior scene: inside the house with periodic camera nudges to prevent the idle camera.
    interior = @{
        Save = 'interior'; SaveDigest = '6BAB3E28576A0439'; Console = 'series-x'; SettleSec = 20; MeasureSec = 300; ShotEverySec = 15
        Steps = 'expect house 60; shot; measure; wait 20; J:150; wait 20; L:150; wait 20; J:150; wait 20; L:150; wait 20; J:150; wait 20; L:150; wait 20; J:150; wait 20; L:150; wait 20; J:150; wait 20; L:150; wait 20; J:150; wait 20; L:150; wait 20; J:150; wait 20; L:150'
        Valid = 'inside the house in free view: walls, beams, room lit by windows, no black bands, no sky'
        Protocol = 'PROTOCOLO-CENA-INTERIOR.md'
        InScene = 'world'
        Checks = @{
            world = @{ Regions = @(@{ X = 0.05; Y = 0.45; W = 0.40; H = 0.40; StdMin = 12 }, @{ X = 0.60; Y = 0.76; W = 0.25; H = 0.06; StdMin = 3 }); DrawsMin = 1000 }
            house = @{ Regions = @(@{ X = 0.05; Y = 0.45; W = 0.40; H = 0.40; StdMin = 12 }, @{ X = 0.45; Y = 0.005; W = 0.50; H = 0.04; LumaMin = 8 }); DrawsMin = 5000 }
        }
    }
    # Manual driving window: no harness input during measurement; human confirms contact sheet.
    'driving-manual' = @{
        Save = 'street'; SaveDigest = '342FBC7F1CE0A83B'; Console = 'series-x'; SettleSec = 5; MeasureSec = 300; ShotEverySec = 15; Manual = $true
        Steps = 'expect world 60; measure'
        Valid = 'street at window start; vehicle driven manually and moving across at least 120 s of captures'
        Protocol = 'PROTOCOLO-CENA-DIRECAO.md'
        InScene = 'world'
        Checks = @{ world = @{ Regions = @(@{ X = 0.05; Y = 0.45; W = 0.40; H = 0.40; StdMin = 12 }, @{ X = 0.60; Y = 0.76; W = 0.25; H = 0.06; StdMin = 3 }); DrawsMin = 1000 } }
    }
    # Repeated save/load cycle through the pause menu.
    saveload = @{
        Save = 'street'; SaveDigest = '342FBC7F1CE0A83B'; Console = 'series-x'; SettleSec = 20; MeasureSec = 300; ShotEverySec = 15
        Steps = 'expect world 30; measure; wait 30; Esc; expect pause 10; Down; Enter; expect gamemenu 10; Down; Enter; expect loadlist 15; Enter; expect loadconfirm 10; Enter; expect loading 20; expect world 120; wait 30; Esc; expect pause 10; Down; Enter; expect gamemenu 10; Down; Enter; expect loadlist 15; Enter; expect loadconfirm 10; Enter; expect loading 20; expect world 120; wait 30; Esc; expect pause 10; Down; Enter; expect gamemenu 10; Down; Enter; expect loadlist 15; Enter; expect loadconfirm 10; Enter; expect loading 20; expect world 120'
        Valid = 'street at start, then three full cycles through pause, Game, load list, confirm, loading screen, and street'
        Protocol = 'PROTOCOLO-CENA-SAVELOAD.md'
        InScene = 'world'
        Checks = @{
            world       = @{ Regions = @(@{ X = 0.05; Y = 0.45; W = 0.40; H = 0.40; StdMin = 12 }, @{ X = 0.60; Y = 0.76; W = 0.25; H = 0.06; StdMin = 3 }); DrawsMin = 1000 }
            pause       = @{ Regions = @(@{ X = 0.02; Y = 0.62; W = 0.24; H = 0.30; LumaMin = 20; LumaMax = 50; StdMax = 8 }, @{ X = 0.02; Y = 0.42; W = 0.24; H = 0.45; StdMin = 12 }); DrawsMax = 200 }
            gamemenu    = @{ Regions = @(@{ X = 0.02; Y = 0.62; W = 0.24; H = 0.30; LumaMin = 20; LumaMax = 50; StdMax = 8 }, @{ X = 0.02; Y = 0.42; W = 0.24; H = 0.45; StdMax = 6 }); DrawsMax = 200 }
            loadlist    = @{ Regions = @(@{ X = 0.02; Y = 0.62; W = 0.24; H = 0.30; LumaMin = 45; LumaMax = 75; StdMax = 8 }, @{ X = 0.05; Y = 0.45; W = 0.40; H = 0.40; LumaMin = 50; LumaMax = 80; StdMax = 10 }) }
            loadconfirm = @{ Regions = @(@{ X = 0.60; Y = 0.76; W = 0.25; H = 0.06; LumaMin = 20; LumaMax = 45; StdMax = 5 }) }
            loading     = @{ DrawsMax = 60 }
        }
    }
    # Dense scene (ADR 0040): balcony at dusk, frozen save, draw-count mark as validity check, no input.
    balcony  = @{
        Save = 'balcony'; SaveDigest = '51122669639D03A1'; Console = 'series-x'; SettleSec = 0; MeasureSec = 300; ShotEverySec = 15
        Steps = 'expect world 60; measure'
        DrawMark = @{ Draws = 10000; HoldSec = 10; TimeoutSec = 240; Tries = 1 }
        Valid = 'house balcony at dusk at spawn, then idle house camera sequences in every capture; never a menu or black'
        Protocol = 'PROTOCOLO-CENA-DENSA.md'
        InScene = 'world'
        Checks = @{
            world = @{ Regions = @(@{ X = 0.05; Y = 0.45; W = 0.40; H = 0.40; StdMin = 12 }, @{ X = 0.60; Y = 0.76; W = 0.25; H = 0.06; StdMin = 3 }); DrawsMin = 1000 }
        }
    }
    # Alias: 'dense' runs the balcony scene (ADR 0040).
    dense    = @{ Alias = 'balcony' }
    # Camera-seek dense variant (retained for backwards compatibility).
    'dense-seek' = @{
        Save = 'interior'; SaveDigest = '6BAB3E28576A0439'; Console = 'series-x'; SettleSec = 10; MeasureSec = 300; ShotEverySec = 15
        Steps = 'expect heavy 30; seek living L:300 6; shot; measure; wait 20; J:150; wait 20; L:150; wait 20; J:150; wait 20; L:150; wait 20; J:150; wait 20; L:150; wait 20; J:150; wait 20; L:150; wait 20; J:150; wait 20; L:150; wait 20; J:150; wait 20; L:150; wait 20; J:150; wait 20; L:150'
        Valid = 'inside the house facing the living room, no black bands, > 6,500 draws/frame at checkpoint'
        Protocol = 'PROTOCOLO-CENA-DENSA.md'
        InScene = 'world'
        Checks = @{
            world  = @{ Regions = @(@{ X = 0.05; Y = 0.45; W = 0.40; H = 0.40; StdMin = 12 }, @{ X = 0.60; Y = 0.76; W = 0.25; H = 0.06; StdMin = 3 }); DrawsMin = 1000 }
            heavy  = @{ Regions = @(@{ X = 0.05; Y = 0.45; W = 0.40; H = 0.40; StdMin = 12 }, @{ X = 0.45; Y = 0.005; W = 0.50; H = 0.04; LumaMin = 8 }); DrawsMin = 3000 }
            living = @{ Regions = @(@{ X = 0.05; Y = 0.45; W = 0.40; H = 0.40; StdMin = 12 }, @{ X = 0.45; Y = 0.005; W = 0.50; H = 0.04; LumaMin = 8 }); DrawsMin = 6500; DrawsMax = 10000 }
        }
    }
}
