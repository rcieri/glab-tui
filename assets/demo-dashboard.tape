Output assets/demo-dashboard.gif

Set FontSize 18
Set FontFamily "JetBrainsMono Nerd Font"
Set Theme "Builtin Dark"
Set Width 1920
Set Height 1200
Set Framerate 10

Type "glab-tui -t dashboard"
Enter
Sleep 5s

# Step from the Dashboard tab into the cards
Enter
Sleep 800ms

# Move right to the Issues card and drill into its queues
Type "l"
Sleep 800ms
Enter
Sleep 1s

# Step through issue queues (live table preview updates below)
Type "j"
Sleep 800ms
Type "k"
Sleep 800ms

# Step back to cards and move to the Contributors card
Escape
Sleep 600ms
Type "l"
Sleep 1s

# Cycle Contributors view: Open work -> 24h -> 7d -> 30d
Type "w"
Sleep 1s
Type "w"
Sleep 1s
Type "w"
Sleep 1.2s

# Drill into Contributors, select a contributor to rescope queues & view activity
Enter
Sleep 800ms
Type "jjjj"
Sleep 800ms
Enter
Sleep 1.5s

# Browse the contributor's recent activity
Type "j"
Sleep 500ms
Type "j"
Sleep 500ms

# Step back out and quit
Escape
Sleep 500ms
Escape
Sleep 500ms
Escape
Sleep 500ms
Type "q"
Sleep 500ms
