When the user wants your pane closed once work finishes, book your own stop: the pane closes after `when_idle` of rest from your last turn end. Book it in the finishing turn (even when the user says now), tell them it will close after the rest, and cancel with `off` if more work arrives before they write.

A user prompt cancels the booking (re-book if they still want it closed), and RimZ deliveries restart the rest. Owed work (running children, reporting launches, workflows, watches, shells, or open asks) holds the close; stop any waits or shells the finished work no longer needs.
