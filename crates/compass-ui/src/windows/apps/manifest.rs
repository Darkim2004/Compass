use quick_xml::events::{BytesStart, Event};
use quick_xml::{Reader, XmlVersion};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PackageApplication {
    pub id: String,
    pub executable: Option<String>,
    pub aliases: Vec<String>,
}

pub fn applications(xml: &str) -> Result<Vec<PackageApplication>, String> {
    let mut reader = Reader::from_str(xml);
    let mut applications = Vec::new();
    let mut depth = 0usize;
    let mut inside: Option<usize> = None;
    loop {
        match reader.read_event() {
            Ok(Event::Start(element)) => {
                depth += 1;
                if visit(&element, inside.is_some(), &mut applications)? {
                    inside = Some(depth);
                }
            }
            Ok(Event::Empty(element)) => {
                visit(&element, inside.is_some(), &mut applications)?;
            }
            Ok(Event::End(_)) => {
                if inside == Some(depth) {
                    inside = None;
                }
                depth = depth.saturating_sub(1);
            }
            Ok(Event::Eof) => return Ok(applications),
            Ok(_) => {}
            Err(error) => {
                return Err(format!(
                    "invalid manifest at byte {}: {error}",
                    reader.buffer_position()
                ))
            }
        }
    }
}

fn visit(
    element: &BytesStart<'_>,
    inside: bool,
    applications: &mut Vec<PackageApplication>,
) -> Result<bool, String> {
    match element.local_name().as_ref() {
        "Application" => {
            applications.push(PackageApplication {
                id: attribute(element, "Id")?.unwrap_or_default(),
                executable: attribute(element, "Executable")?,
                aliases: Vec::new(),
            });
            Ok(true)
        }
        "ExecutionAlias" if inside => {
            if let (Some(alias), Some(application)) =
                (attribute(element, "Alias")?, applications.last_mut())
            {
                application.aliases.push(alias);
            }
            Ok(false)
        }
        _ => Ok(false),
    }
}

fn attribute(element: &BytesStart<'_>, name: &str) -> Result<Option<String>, String> {
    for attribute in element.attributes() {
        let attribute =
            attribute.map_err(|error| format!("invalid manifest attribute: {error}"))?;
        if attribute.key.local_name().as_ref() == name {
            let value = attribute
                .normalized_value(XmlVersion::Implicit1_0)
                .map_err(|error| format!("invalid manifest attribute {name}: {error}"))?;
            return Ok(Some(value.into_owned()));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests;
