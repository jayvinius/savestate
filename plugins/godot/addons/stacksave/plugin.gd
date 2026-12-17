@tool
extends EditorPlugin

const Changes = preload("changes.gd")
const Compare = preload("compare.gd")
var dock := VBoxContainer.new()
var tree := Changes.new()
var message := Label.new()
var name_box := LineEdit.new()
var target := OptionButton.new()
var worker := Thread.new()
var busy := false
var startup_scan := true
var owners := {}
var last_asset := ""
var agent_pid := -1
var root := ProjectSettings.globalize_path("res://")
var executable := OS.get_environment("STACKSAVE_BIN")
var dialog := ConfirmationDialog.new()
var detail := VBoxContainer.new()
var action := Callable()
var loose_files := {}
var record_title := ""
var recorded := ""

func _enter_tree() -> void:
	if executable.is_empty():
		executable = "vcs"
	dock.name = "Stacksave"
	dock.custom_minimum_size.x = 280
	var bar := row()
	name_box.placeholder_text = "New changelist"
	name_box.size_flags_horizontal = Control.SIZE_EXPAND_FILL
	bar.add_child(name_box)
	button(bar, "Create", create_group)
	button(bar, "Refresh", refresh)

	bar = row()
	button(bar, "Record layer…", preview_layer)
	button(bar, "Stack", func(): run(["layers"]))
	button(bar, "Review inbox", func(): run(["inbox","--json"]))
	bar = row()
	button(bar, "Submit stack…", func(): run(["publish_preview","submit"]))
	button(bar, "Land stack…", func(): run(["publish_preview","land"]))
	var timer := Timer.new()
	timer.wait_time = 0.75
	timer.timeout.connect(inspect_selection)
	timer.autostart = true
	dock.add_child(timer)
	tree.hide_root = true
	tree.size_flags_vertical = Control.SIZE_EXPAND_FILL
	tree.custom_minimum_size.y = 150
	tree.transfer.connect(transfer)
	dock.add_child(tree)
	bar = row()
	target.size_flags_horizontal = Control.SIZE_EXPAND_FILL
	bar.add_child(target)
	button(bar, "Stage", stage_file)
	button(bar, "Hunks…", func(): file_action("hunks"))
	bar = row()
	button(bar, "Diff", func(): group_action("staged"))
	button(bar, "Compare", func(): file_action("compare"))
	button(bar, "Shelve", func(): group_action("shelve"))
	button(bar, "Apply shelf", func(): group_action("unshelve"))
	bar = row()
	button(bar, "Capture locally", func(): group_action("capture"))
	button(bar, "Submit only…", func(): group_action("submit"))
	bar = row()
	button(bar, "Owners", func(): run(["locks","--json"]))
	button(bar, "Lock asset", func(): lock_asset("lock"))
	button(bar, "Unlock", func(): lock_asset("unlock"))
	message.autowrap_mode = TextServer.AUTOWRAP_WORD_SMART
	dock.add_child(message)
	dock.add_child(dialog)
	var scroll := ScrollContainer.new()
	scroll.custom_minimum_size = Vector2(640,380)
	dialog.add_child(scroll)
	scroll.add_child(detail)
	dialog.confirmed.connect(func():
		if action.is_valid():
			action.call()
	)
	dialog.visibility_changed.connect(func():
		if not dialog.visible:
			dialog.get_ok_button().disabled = false
			for child in detail.get_children():
				child.queue_free()
	)
	add_control_to_dock(DOCK_SLOT_RIGHT_BL, dock)
	refresh()

func _exit_tree() -> void:
	if agent_pid > 0 and OS.is_process_running(agent_pid):
		OS.kill(agent_pid)
	if worker.is_started():
		worker.wait_to_finish()
	remove_control_from_docks(dock)
	dock.free()

func row() -> HBoxContainer:
	var bar := HBoxContainer.new()
	dock.add_child(bar)
	return bar

func button(bar: Control, title: String, fn: Callable) -> void:
	var b := Button.new()
	b.text = title
	b.pressed.connect(fn)
	bar.add_child(b)

func create_group() -> void:
	if not name_box.text.strip_edges().is_empty():
		run(["change",name_box.text.strip_edges()])

func refresh() -> void:
	run(["pending"])

func selected() -> Dictionary:
	var item := tree.get_selected()
	return item.get_metadata(0) if item else {}

func transfer(src: Dictionary, dest: Dictionary) -> void:
	if dest.group == "":
		run(["unstage",src.path])
	elif dest.group != src.group:
		run(["stage" if src.group == "" else "move",dest.group,src.path])

func preview_layer() -> void:
	var files := []
	for path in loose_files:
		if loose_files[path].is_checked(0):
			files.append(path)
	if files.is_empty():
		var item := selected()
		if item.has("path") and item.group == "" and loose_files.has(item.path):
			files.append(item.path)
	if files.is_empty():
		message.text = "Check files under Unassigned or select one changed file."
		return
	run(["record-preview","--"] + files)

func show_record(data: Dictionary) -> void:
	var title := LineEdit.new()
	title.placeholder_text = "Describe this layer"
	title.text = record_title
	detail.add_child(title)
	var preview := TextEdit.new()
	preview.editable = false
	preview.custom_minimum_size = Vector2(604, 310)
	preview.text = data.patch
	detail.add_child(preview)
	var prompt := Label.new()
	prompt.text = "Only these saved files will be recorded locally. Other edits stay in your workspace."
	detail.add_child(prompt)
	var ok := dialog.get_ok_button()
	ok.disabled = title.text.strip_edges().is_empty()
	title.text_changed.connect(func(text: String):
		record_title = text
		ok.disabled = text.strip_edges().is_empty()
	)
	show_detail("New stack layer · %d files" % data.paths.size(), "Record layer", func():
		record_title = title.text.strip_edges()
		if not record_title.is_empty():
			run(["record","--expect",data.digest,record_title,"--"] + data.paths)
	)
	title.grab_focus()

func stage_file() -> void:
	if target.selected >= 0 and selected().has("path"):
		transfer(selected(),{"group":target.get_item_text(target.selected)})
	else:
		message.text = "Create a changelist and select a file."

func file_action(cmd: String) -> void:
	var data := selected()
	if not data.has("path"):
		message.text = "Select a file first."
	elif cmd == "hunks" and target.selected < 0:
		message.text = "Create a target changelist first."
	elif cmd == "compare" and data.group != "":
		run([cmd,data.path,data.group])
	else:
		run([cmd,data.path])

func group_action(cmd: String) -> void:
	var data := selected()
	if data.get("group","") == "" or (data.kind == "shelf") != (cmd == "unshelve"):
		message.text = "Select a shelf." if cmd == "unshelve" else "Select a changelist."
	elif cmd == "submit":
		run(["staged",data.group,"confirm"])
	else:
		run([cmd,data.group])

func lock_asset(cmd: String) -> void:
	var files := EditorInterface.get_selected_paths()
	var path := files[0] if files.size() == 1 else ""
	if path.begins_with("res://") and not path.ends_with("/"):
		run([cmd,path.trim_prefix("res://")])
	else:
		message.text = "Select a file in the FileSystem dock."

func run(args: Array) -> void:
	if busy:
		return
	busy = true
	message.text = "Running " + args[0] + "…"
	var err := worker.start(execute.bind(args))
	if err != OK:
		busy = false
		message.text = error_string(err)

func execute(args: Array) -> void:
	var out := []
	var argv := ["staged",args[1],"--version"] if args[0] == "staged" else args
	if args[0] == "publish_preview":
		argv = ["show","--stack","--version"]
	var code := OS.execute(executable, ["-C",root] + argv, out, true)
	finish.call_deferred(args,code,"".join(out).strip_edges())

func finish(args: Array, code: int, output: String) -> void:
	worker.wait_to_finish()
	# Godot may create or replace imported files during the initial scan.
	# Retry the read once, keeping actions disabled until it settles.
	if args[0] == "pending" and startup_scan:
		startup_scan = false
		if code > 0:
			message.text = "Retrying initial file scan…"
			await get_tree().create_timer(0.15).timeout
			if not is_inside_tree():
				return
			busy = false
			refresh()
			return
	busy = false
	if code != 0:
		message.text = output.left(500) if code != -1 else "Set STACKSAVE_BIN to the vcs executable."
		return
	match args[0]:
		"pending":
			populate(JSON.parse_string(output))
			if agent_pid == -1 and not FileAccess.file_exists("res://.vcs/shared"):
				agent_pid = OS.create_process(executable, ["-C",root,"agent"])
			message.text = recorded if not recorded.is_empty() else "Check files to record a layer. Save editor changes first."
			recorded = ""
		"record-preview":
			show_record(JSON.parse_string(output))
		"record":
			recorded = "Recorded " + record_title + " · " + output.left(8)
			record_title = ""
			refresh()
		"inbox":
			show_inbox(JSON.parse_string(output))
		"review":
			show_review(args[2], JSON.parse_string(output))
		"approve":
			message.text = output
		"layers":
			show_layers(JSON.parse_string(output))
		"publish_preview":
			var version := output.get_slice("\n", 0)
			var preview := TextEdit.new()
			preview.editable = false
			preview.custom_minimum_size = Vector2(604, 340)
			preview.text = output.substr(version.length()).strip_edges()
			detail.add_child(preview)
			var submit: bool = args[1] == "submit"
			var command := ["submit","--stack"] if submit else ["land"]
			show_detail("Saved layers only · excludes unsaved edits", "Submit for review" if submit else "Land all layers", run.bind(command + ["--expect",version]))
		"show":
			var patch := Label.new()
			patch.text = output
			detail.add_child(patch)
			show_detail("Saved layer","Close",Callable())
		"locks":
			if args[1] == "--inspect":
				var info: Dictionary = JSON.parse_string(output)
				if info.owner != null:
					message.text = args[2]+" is locked by "+str(info.owner)
				elif info.exclusive:
					var note := Label.new()
					note.text = args[2]+" requires an exclusive lock to publish."
					detail.add_child(note)
					show_detail("Before editing this asset", "Lock now", run.bind(["lock",args[2]]))
				else:
					message.text = "No exclusive lock required for "+args[2]
				return
			owners = JSON.parse_string(output)
			var key := last_asset.trim_prefix("res://").to_lower()
			if owners.has(key):
				message.text = last_asset.get_file()+" is locked by "+owners[key][0]
			else:
				refresh()
		"lock","unlock":
			run(["locks","--json"])
		"staged":
			var confirm := args.size() == 3
			var text := Label.new()
			text.text = output.get_slice("\n",0) if not output.contains("\n") else output.substr(output.find("\n")+1)
			detail.add_child(text)
			show_detail(args[1], "Submit only this change" if confirm else "Close", run.bind(["submit","--only",args[1],"--expect",output.get_slice("\n",0)]) if confirm else Callable())
		"hunks":
			show_hunks(args[1], JSON.parse_string(output))
		"compare":
			var view := Compare.new()
			detail.add_child(view)
			view.setup(args[1].get_extension())
			show_detail(args[1],"Close",Callable())
		_:
			if args[0] == "change":
				name_box.clear()
			if args[0] in ["shelve","unshelve","edit","reorder"]:
				EditorInterface.get_resource_filesystem().scan()
			refresh()

func entry(parent: TreeItem, title: String, data: Dictionary) -> TreeItem:
	var item := tree.create_item(parent)
	item.set_text(0,title)
	item.set_metadata(0,data)
	return item

func populate(data: Dictionary) -> void:
	var previous := target.get_item_text(target.selected) if target.selected >= 0 else ""
	target.clear()
	loose_files.clear()
	tree.clear()
	var base := tree.create_item()
	for group in data.groups:
		target.add_item(group)
		if group == previous:
			target.select(target.item_count-1)
		var parent := entry(base,group,{"kind":"group","group":group})
		for file in data.groups[group]:
			var suffix := "  [stale]" if file.stale else ("  [more edits]" if file.extra else "")
			add_file(parent,file.path,group,suffix)
	var loose := entry(base,"Unassigned",{"kind":"group","group":""})
	for path in data.unassigned:
		add_file(loose,path,"","")
	for shelf in data.shelves:
		entry(base,"Shelf · "+shelf,{"kind":"shelf","group":shelf})
	for path in owners:
		entry(base,"Locked · "+owners[path][0]+" · "+path,{"kind":"lock","group":""})

func add_file(parent: TreeItem, path: String, group: String, suffix: String) -> void:
	if owners.has(path.to_lower()):
		suffix += "  🔒 " + owners[path.to_lower()][0]
	var item := entry(parent,path+suffix,{"kind":"file","group":group,"path":path})
	if group == "":
		item.set_cell_mode(0, TreeItem.CELL_MODE_CHECK)
		item.set_text(0, path+suffix)
		item.set_editable(0, true)
		loose_files[path] = item

func show_detail(title: String, ok: String, callback: Callable) -> void:
	message.text = title
	action = callback
	dialog.title = title
	dialog.ok_button_text = ok
	dialog.popup_centered()

func show_hunks(path: String, data: Dictionary) -> void:
	var checks := []
	for hunk in data.hunks:
		var check := CheckBox.new()
		check.text = hunk
		detail.add_child(check)
		checks.append(check)
	var group := target.get_item_text(target.selected)
	show_detail("Replace selection for "+path,"Stage in "+group,func():
		var picks := []
		for i in checks.size():
			if checks[i].button_pressed:
				picks.append(str(i+1))
		if not picks.is_empty():
			run(["stage",group,"--hunks",data.token+":"+",".join(picks),path])
	)

func stack_action(args: Array) -> void:
	dialog.hide()
	run(args)

func show_layers(layers: Array) -> void:
	for layer in layers:
		var position := int(layer.position)
		if position == 0:
			continue
		var bar := HBoxContainer.new()
		detail.add_child(bar)
		var title := Label.new()
		title.text = ("● " if layer.active else "   ") + str(position) + "   " + layer.message
		title.tooltip_text = layer.revision
		title.custom_minimum_size.x = 290
		title.clip_text = true
		bar.add_child(title)
		button(bar,"Diff",stack_action.bind(["show",layer.change]))
		if not layer.active:
			button(bar,"Edit",stack_action.bind(["edit",layer.change]))
		if position > 1:
			button(bar,"↑",stack_action.bind(["reorder",layer.change,str(position-1)]))
		if position < layers.size()-1:
			button(bar,"↓",stack_action.bind(["reorder",layer.change,str(position+1)]))
	show_detail("Saved stack · base first","Close",Callable())

func inspect_selection() -> void:
	if busy or dialog.visible or not dock.is_visible_in_tree():
		return
	var files := EditorInterface.get_selected_paths()
	var path := files[0] if files.size() == 1 else ""
	if path == last_asset:
		return
	last_asset = path
	if path.begins_with("res://") and not path.ends_with("/") and OS.has_environment("STACK_KEY"):
		run(["locks","--inspect",path.trim_prefix("res://")])

func show_inbox(rows: Array) -> void:
	if rows.is_empty():
		message.text = "No open stacks on this stream."
		return
	for item in rows:
		var tip := str(item).get_slice(" ", 0)
		button(detail, str(item).trim_prefix(tip).strip_edges(), stack_action.bind(["review","--stack",tip,"--json"]))
	show_detail("Review inbox · choose a stack", "Close", Callable())

func show_review(tip: String, data: Dictionary) -> void:
	var choices := []
	var selector := OptionButton.new()
	var navigation := HBoxContainer.new()
	detail.add_child(navigation)
	selector.size_flags_horizontal = Control.SIZE_EXPAND_FILL
	selector.clip_text = true
	selector.add_item("Combined changes")
	navigation.add_child(selector)
	var pending := []
	var patch := TextEdit.new()
	patch.editable = false
	patch.custom_minimum_size = Vector2(604, 300)
	patch.text = data.combined if not data.combined.is_empty() else data.notice
	if data.layers.size() == 1:
		patch.text = data.layers[0].patch
	if patch.text.is_empty():
		patch.text = "No net changes."
	var views := [patch.text]
	for i in data.layers.size():
		var layer: Dictionary = data.layers[i]
		var title := str(i + 1) + " · " + str(layer.message).get_slice("\n", 0) + " · " + str(layer.author)
		var text := str(layer.patch)
		for event in layer.events:
			if event.action == "comment":
				text += "\n" + event.user + (" · earlier revision" if event.version != layer.revision else "") + "\n" + event.text + "\n"
		views.append(text)
		var status := "✓ Unchanged patch" if layer.carried else ("✓ Approved" if layer.approved else "Needs review")
		selector.add_item(status + " · " + title)
		if not layer.approved:
			pending.append(i + 1)
		var choice := CheckBox.new()
		choice.text = title + "  " + status
		choice.tooltip_text = layer.revision
		choice.clip_text = true
		choices.append(choice)
	var since_button: Button
	var since_index := views.size()
	var has_previous: bool = not data.get("since_review", "").is_empty()
	if has_previous:
		since_button = Button.new()
		selector.add_item("Since my previous review")
		views.append(data.since_review)
		since_button.text = "Since last review"
		since_button.pressed.connect(func():
			var index := 0 if selector.selected == since_index else since_index
			selector.select(index)
			selector.item_selected.emit(index)
		)
		navigation.add_child(since_button)
	selector.item_selected.connect(func(index):
		patch.text = views[index]
		patch.scroll_vertical = 0
		if has_previous:
			since_button.text = "Combined diff" if index == since_index else "Since last review"
	)
	selector.select(0)
	if not pending.is_empty():
		button(navigation, "Next needing review", func():
			var target: int = pending[0]
			for index in pending:
				if index > selector.selected:
					target = index
					break
			selector.select(target)
			selector.item_selected.emit(target)
		)
	detail.add_child(patch)
	var all_layers := CheckBox.new()
	all_layers.text = "Select all layers"
	all_layers.toggled.connect(func(enabled):
		for choice in choices:
			choice.set_pressed_no_signal(enabled)
	)
	detail.add_child(all_layers)
	for choice in choices:
		detail.add_child(choice)
		choice.toggled.connect(func(_enabled):
			all_layers.set_pressed_no_signal(choices.all(func(c): return c.button_pressed))
		)
	show_detail("Review stack · " + tip.left(8), "Approve selected", func():
		var picks := []
		for i in choices.size():
			if choices[i].button_pressed:
				picks.append(str(i + 1))
		if picks.is_empty():
			message.text = "No layers selected. No approvals sent."
			return
		var flags := ["--all"] if picks.size() == choices.size() else ["--layers", ",".join(picks)]
		run(["approve","--stack",tip] + flags + ["--expect", data.digest])
	)
