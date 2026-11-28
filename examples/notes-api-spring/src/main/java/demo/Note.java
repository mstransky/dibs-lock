package demo;

import dev.dibs.jpa.DibsScope;
import javax.persistence.Entity;
import javax.persistence.GeneratedValue;
import javax.persistence.Id;
import javax.persistence.Version;

/** The aggregate root. {@code @DibsScope} makes note 42 the Dibs key {@code note/42}; {@code @Version} is the check. */
@Entity
@DibsScope("note")
public class Note {
    @Id @GeneratedValue Long id;
    @Version long version;
    String text;

    protected Note() {}
    public Note(String text) { this.text = text; }

    public Long getId() { return id; }
    public long getVersion() { return version; }
    public String getText() { return text; }
    public void setText(String text) { this.text = text; }
}
